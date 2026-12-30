"""CLI contract for the independent scene LINE report."""
import json
import math
import os
import subprocess
from itertools import pairwise

import pytest
from common import cad_bin

ezdxf = pytest.importorskip("ezdxf")


def invoke(path, *args, command="measure", **env):
    cli_args = [cad_bin(), "measure", path, "--loops", "--json", *args] if command == "loops" else [cad_bin(), command, path, "--json", *args]
    return json.loads(subprocess.check_output(
        cli_args,
        env=dict(os.environ, **env), timeout=30))


def ring(space, points, layer="0"):
    return [space.add_line(a, b, dxfattribs={"layer": layer}).dxf.handle
            for a, b in zip(points, points[1:] + points[:1])]


@pytest.mark.parametrize("layer", [None, "A", "B"])
def test_layer_areas_skip_whole_union(tmp_path, layer):
    doc = ezdxf.new("R2010", units=4)
    space = doc.modelspace()
    for name in ("A", "B"):
        doc.layers.add(name)
    for x in (0, 5):
        space.add_lwpolyline([(x, 0), (x + 10, 0), (x + 10, 10), (x, 10)],
                             close=True, dxfattribs={"layer": "A"})
    space.add_lwpolyline([(1, 1), (3, 1), (3, 3), (1, 3)], close=True,
                         dxfattribs={"layer": "A"})
    ring(space, [(0, 0), (10, 0), (10, 10), (0, 10)], "B")
    path = tmp_path / "layers.dxf"
    doc.saveas(path)
    args = [path, "--layout", "Model", "--scale", "2"]
    if layer:
        args.extend(["--layer", layer])
    full = invoke(*args)
    args.extend(["--only", "layer-areas"])
    trace = tmp_path / "only.jsonl"
    result = invoke(*args, MAIYULAO_TRACE_JSONL=str(trace), RAYON_NUM_THREADS="1")
    assert result["only"] == "layer-areas" and not result["degraded"]
    assert "total_net_area" not in result and "total_gross_area" not in result
    assert result["by_layer"] == full["by_layer"] == invoke(*args, RAYON_NUM_THREADS="8")["by_layer"]
    expected = {"A": (150 - 4) * 4, "B": 100 * 4}
    assert {row["layer"]: row["closed_area"] for row in result["by_layer"]} == {
        key: value for key, value in expected.items() if layer is None or key == layer
    }
    events = [json.loads(s) for s in trace.read_text().splitlines()]
    assert any(e["node"] == "area.loops_summary" and e["data"]["layers_only"] for e in events)
    assert not any(e["node"] == "area.after_overlay" for e in events)
    limited = invoke(*args, MAIYULAO_CAD_LOOP_WORK_BUDGET="0")
    assert limited["degraded"]
    assert all(r["closed_area"] is None for r in limited["by_layer"])


@pytest.mark.parametrize("case,net,count,reason", [
    ("reversed_shared", 96, 2, None),
    ("grid", 96, 3, None),
    ("hole", 84, 2, None),
    ("large_offset", 96, 1, None),
    ("sloping", 96, 1, "non_horizontal"),
    ("different_z", 96, 2, "different_planes"),
    ("pinched", 90, 2, "complex_junction"),
])
def test_production_polygonizer(tmp_path, case, net, count, reason):
    doc = ezdxf.new("R2010", units=4)
    space = doc.modelspace()
    x = 1e8 if case == "large_offset" else 0
    pts = [(x, 0), (x+12, 0), (x+12, 8), (x, 8)]
    if case == "sloping":
        pts[0] = (0, 0, 2)
    ring(space, pts)
    if case == "reversed_shared":
        space.add_line((12, 0), (0, 0))
        space.add_line((4, 0), (4, 8))
    elif case == "grid":
        for u in (3, 8):
            space.add_line((u, -1), (u, 9))
    elif case == "hole":
        ring(space, [(2, 2), (6, 2), (6, 5), (2, 5)])
    elif case == "different_z":
        space.add_line((3, 0, 1), (3, 8, 1))
    elif case == "pinched":
        ring(space, [(0, 0), (4, 2), (2, 4)])
    path = tmp_path / "plan.dxf"
    doc.saveas(path)
    for command in ("measure", "loops", "audit"):
        trace = tmp_path / f"{command}.jsonl"
        result = invoke(path, "--no-rotate", "--layout", "Model", command=command,
                        CADPEEK_TRACE_JSONL=str(trace))
        fallback = tmp_path / f"{command}-fallback.jsonl"
        legacy = invoke(path, "--no-rotate", "--layout", "Model", command=command,
                        CADPEEK_POLYGONIZER="legacy", CADPEEK_TRACE_JSONL=str(fallback))
        assert result == legacy
        with fallback.open() as records:
            reasons = [e["data"]["reason"] for e in map(json.loads, records)
                       if e["node"] == "topo.polygonizer"]
        assert reasons and set(reasons) == {"legacy_requested"}
        suffix = "_cad" if command == "audit" else ""
        assert result["total_net_area" + suffix] == pytest.approx(net)
        assert result["total_gross_area" + suffix] == pytest.approx(96)
        with trace.open() as records:
            events = [e["data"] for e in map(json.loads, records)
                      if e["node"] == "topo.polygonizer"]
        assert events
        if reason:
            assert all(e["used"] == "legacy" and e["reason"] == reason for e in events)
        else:
            assert all(e["used"] == "geo-polygonize-core" for e in events)
            assert sum(e["faces"] for e in events) == count


@pytest.mark.parametrize("size", [3, 5])
@pytest.mark.parametrize("reverse", [False, True])
def test_verified_interior_partitions(tmp_path, size, reverse):
    from shapely.geometry import LineString
    from shapely.ops import polygonize_full

    doc = ezdxf.new("R2010", units=4)
    model = doc.modelspace()
    lines = []
    for i in range(size + 1):
        for j in range(size):
            for a, b in [((i, j), (i, j+1)), ((j, i), (j+1, i))]:
                # Every grid intersection is already an endpoint. No
                # continuous source interval can certify a crossing here.
                if reverse:
                    a, b = b, a
                model.add_line(a, b)
                lines.append(LineString([a, b]))
    polygons, cuts, dangles, invalid = polygonize_full(lines)
    assert cuts.is_empty and dangles.is_empty and invalid.is_empty
    assert len(polygons.geoms) == size**2
    assert all(p.area == 1 for p in polygons.geoms)
    path = tmp_path / "interior.dxf"
    doc.saveas(path)
    for action in ("measure", "loops", "audit"):
        trace = tmp_path / f"{action}.jsonl"
        args = ["--no-rotate", "--layout", "Model"]
        result = invoke(path, *args, command=action, CADPEEK_TRACE_JSONL=str(trace))
        assert result == invoke(path, *args, command=action, CADPEEK_POLYGONIZER="legacy")
        records = [json.loads(line) for line in trace.read_text().splitlines()]
        events = [r["data"] for r in records if r["node"] == "topo.polygonizer"]
        checks = [r["data"] for r in records if r["node"] == "topo.polygonizer_verified"]
        assert events and len(events) == len(checks)
        assert all(e["used"] == "geo-polygonize-core" and e["faces"] == size**2 for e in events)
        assert all(e["interior"] == (size-2)**2 for e in checks)
        assert result["total_net_area_cad" if action == "audit" else "total_net_area"] == size**2
        assert "touching_hole_candidate_count" not in result
        if action == "loops":
            assert len(result["loops"]) == size**2
            assert all(r["area"] == 1 and r["measurement"]["source_records"] == 4
                       for r in result["loops"])


@pytest.mark.parametrize("reverse", [False, True])
def test_walk_buffers_preserve_disjoint_touching_holes(tmp_path, reverse):
    doc = ezdxf.new("R2010", units=4)
    model = doc.modelspace()
    count = 16
    for index in range(count):
        x = 20 * index
        outside = [(x, 0), (x+12, 0), (x+12, 12), (x, 12)]
        inside = [(x+6, 0), (x+12, 6), (x+6, 12), (x, 6)]
        ring(model, outside[::-1] if reverse else outside)
        if index % 2 == 0:
            ring(model, inside if reverse else inside[::-1])
        if index:
            # A single stitch job splits into independent components after pruning.
            model.add_line((x-8, 0), (x, 0))
    path = tmp_path / "walk_buffers.dxf"
    doc.saveas(path)
    for action in ("loops", "measure", "audit"):
        args = ["--layout", "Model", "--no-rotate"]
        result = invoke(path, *args, command=action, CADPEEK_POLYGONIZER="legacy")
        assert result == invoke(path, *args, command=action)
        key = "total_net_area_cad" if action == "audit" else "total_net_area"
        assert result[key] == pytest.approx(count * 144 - (count // 2) * 72)
        assert result["touching_hole_candidate_count"] == count // 2
        if action == "loops":
            assert result["total"] == count + count // 2
            holes = [r for r in result["loops"] if "touching_hole_candidate" in r]
            assert sorted(r["bbox"][0] for r in holes) == list(range(0, count * 20, 40))
            assert all(r["touching_hole_candidate"]["dual_depth"] == 2 for r in holes)
            assert len({json.dumps(r["touching_hole_candidate"]["sample"]["source_ref"],
                                   sort_keys=True) for r in holes}) == count // 2


def test_surrounded_touching_hole_keeps_dual_depth(tmp_path):
    doc = ezdxf.new("R2010", units=4)
    model = doc.modelspace()
    ring(model, [(0, 0), (12, 0), (12, 12), (0, 12)])
    # Four contacts split the outer strip into four triangles. None
    # of the four interior sides continues a partition from a T stem.
    ring(model, [(6, 0), (12, 6), (6, 12), (0, 6)])
    path = tmp_path / "touching.dxf"
    doc.saveas(path)
    for action in ("measure", "loops", "audit"):
        trace = tmp_path / f"{action}.jsonl"
        result = invoke(path, "--no-rotate", command=action, CADPEEK_TRACE_JSONL=str(trace))
        assert result == invoke(path, "--no-rotate", command=action, CADPEEK_POLYGONIZER="legacy")
        events = [e["data"] for e in map(json.loads, trace.read_text().splitlines())
                  if e["node"] == "topo.polygonizer"]
        assert events and all(e["used"] == "legacy" and e["reason"] == "inner_cell" for e in events)
        assert result["touching_hole_candidate_count"] == 1
        assert result["total_net_area_cad" if action == "audit" else "total_net_area"] == pytest.approx(72)
        if action == "loops":
            hole, = [r for r in result["loops"] if "touching_hole_candidate" in r]
            assert hole["touching_hole_candidate"]["dual_depth"] == 2
            assert hole["touching_hole_candidate"]["sample"]["source_ref"]


@pytest.mark.parametrize("case", ["arc", "ellipse", "positive", "negative", "polyline", "height", "split", "duplicate"])
def test_mixed_production_polygonizer(tmp_path, case):
    doc = ezdxf.new("R2010", units=4)
    space = doc.modelspace()
    z = 12
    a, b = (4, 0, z), (-4, 0, z)
    expected = 8 * math.pi
    reason = None
    if case == "ellipse":
        space.add_ellipse((0, 0, z), (4, 0, 0), 0.5, 0, math.pi)
        expected /= 2
    elif case in ("positive", "negative"):
        sign = 1 if case == "positive" else -1
        space.add_lwpolyline([(4*sign, 0, sign), (-4*sign, 0, 0)],
                             format="xyb", dxfattribs={"elevation": z})
    elif case == "polyline":
        space.add_polyline3d([a, (4, 3, z), (-4, 3, z), b])
        expected = 24
    else:
        space.add_arc((0, 0, z), 4, 0, 180)
        if case == "height":
            reason = "different_planes"
        if case == "split":
            space.add_line((1, -1, z), (1, 5, z))
            # Compare this cut against the circular segment below.
        if case == "duplicate":
            space.add_arc((0, 0, z), 4, 0, 180)
    base = z + (case == "height")
    space.add_line((-4, 0, base), (4, 0, base))
    path = tmp_path / "mixed.dxf"
    doc.saveas(path)
    for command in ("measure", "loops", "audit"):
        trace = tmp_path / f"{command}.jsonl"
        result = invoke(path, "--no-rotate", "--layout", "Model", command=command,
                        CADPEEK_TRACE_JSONL=str(trace))
        legacy = invoke(path, "--no-rotate", "--layout", "Model", command=command,
                        CADPEEK_POLYGONIZER="legacy")
        assert result == legacy
        with trace.open() as records:
            events = [e["data"] for e in map(json.loads, records) if e["node"] == "topo.polygonizer"]
        assert events
        if reason:
            assert all(e["used"] == "legacy" and e["reason"] == reason for e in events), events
        else:
            assert all(e["used"] == "geo-polygonize-core" and e["z"] == z for e in events), events
            assert all((e["arcs"] > 0) == (case != "polyline") for e in events)
            if case == "duplicate" and command == "loops":
                assert result["loops"][0]["measurement"]["source_records"] == 2*events[0]["arcs"] + 1
            suffix = "_cad" if command == "audit" else ""
            if case == "split":
                assert all(e["modified_arcs"] == 2 and e["faces"] == 2 for e in events)
                assert result["area_certainty"] == "approximate"
                # The graph uses the split chord, not the exact line/arc intersection.
                assert result["total_net_area" + suffix] == pytest.approx(expected, abs=2e-5)
                if command == "loops":
                    right = 8 * math.acos(.25) - .5 * math.sqrt(15)
                    assert sorted(f["area"] for f in result["loops"]) == pytest.approx(
                        [right, expected - right], abs=2e-5)
            else:
                assert result["total_net_area" + suffix] == pytest.approx(expected, abs=1e-7)


@pytest.mark.parametrize("kind", ["arc", "spline"])
@pytest.mark.parametrize("first", [False, True])
def test_conflicting_curves_keep_all_sources(tmp_path, kind, first):
    doc = ezdxf.new("R2010", units=4)
    space = doc.modelspace()
    # The first segment of the sampled arc, or a second spline with the
    # opposite parameterization. Neither is an identical directed interval.
    def add_curve():
        if kind == "arc":
            space.add_arc((0, 0), 4, 0, 180)
        else:
            space.add_open_spline([(-4, 0), (0, 6), (4, 0)], degree=2)

    def add_other():
        if kind == "arc":
            space.add_line((4, 0), (4*math.cos(math.pi/32), 4*math.sin(math.pi/32)))
        else:
            space.add_open_spline([(4, 0), (0, 6), (-4, 0)], degree=2)

    for add in ([add_other, add_curve, add_curve] if first else [add_curve, add_other, add_curve]):
        add()
    space.add_line((-4, 0), (4, 0))
    path = tmp_path / "conflict.dxf"
    doc.saveas(path)
    trace = tmp_path / "conflict.jsonl"
    result = invoke(path, "--no-rotate", command="loops", CADPEEK_TRACE_JSONL=str(trace))
    assert result == invoke(path, "--no-rotate", command="loops", CADPEEK_POLYGONIZER="legacy")
    events = [e["data"] for e in map(json.loads, trace.read_text().splitlines())
              if e["node"] == "topo.polygonizer"]
    reason = "ambiguous_curve" if kind == "arc" else "ambiguous_spline"
    assert events and all(e["used"] == "legacy" and e["reason"] == reason for e in events)
    assert result["loops"][0]["measurement"]["source_records"] > 64


@pytest.mark.parametrize("reverse", [False, True])
@pytest.mark.parametrize("case", ["slope", "duplicate_z", "height", "nested_z", "pinch"])
def test_disjoint_group_polygonizer(tmp_path, case, reverse):
    doc = ezdxf.new("R2010", units=4)
    space = doc.modelspace()
    # Bridges force a single stitching job but do not belong to any face.
    for x in ([24, 12, 0] if reverse else [0, 12, 24]):
        z = 3 if x == 12 and case == "height" else 0
        points = [(x, 0, z), (x+8, 0, z), (x+8, 8, z), (x, 8, z)]
        if x == 12 and case == "slope":
            points[2] = (x+8, 8, 1)
        ring(space, points)
        if x == 12:
            if case == "duplicate_z":
                space.add_line((12, 0, 2), (20, 0, 2))
            if case == "nested_z":
                ring(space, [(14, 2, 2), (18, 2, 2), (18, 6, 2), (14, 6, 2)])
                space.add_line((12, 2), (14, 2))
            if case == "pinch":
                ring(space, [(12, 0), (16, 2), (14, 4)])
    space.add_line((8, 0), (12, 0))
    space.add_line((20, 0), (24, 0))
    path = tmp_path / "groups.dxf"
    doc.saveas(path)
    hole = {"nested_z": 16, "pinch": 6}.get(case, 0)
    for action in ("loops", "measure", "audit"):
        trace = tmp_path / f"{action}.jsonl"
        args = ["--layout", "Model", "--no-rotate"]
        result = invoke(path, *args, command=action, CADPEEK_TRACE_JSONL=str(trace))
        assert result == invoke(path, *args, command=action, CADPEEK_POLYGONIZER="legacy")
        suffix = "_cad" if action == "audit" else ""
        assert result["total_net_area"+suffix] == pytest.approx(192-hole)
        assert result["total_gross_area"+suffix] == pytest.approx(192)
        if action == "loops":
            assert result["total"] == 3 + bool(hole)
            assert all(row["measurement"]["sample_source_ref"] for row in result["loops"])
        events = [json.loads(line) for line in trace.read_text().splitlines()]
        decisions = [e["data"] for e in events if e["node"] == "topo.polygonizer"]
        assert decisions
        for decision in decisions:
            assert decision["library_edges"] + decision["legacy_edges"] == decision["edges"]
            if case == "height":
                assert decision["used"] == "geo-polygonize-core"
                assert decision["faces"] == 3
            else:
                assert decision["used"] == "mixed"
                assert decision["library_edges"] == 8 and decision["faces"] == 2


def test_polygonizer_retry_budget_preserves_remaining_faces(tmp_path):
    doc = ezdxf.new("R2010", units=4)
    space = doc.modelspace()
    for i in range(70):
        x, z = 12 * i, i % 2
        ring(space, [(x, 0, z), (x+8, 0, z), (x+8, 8, z), (x, 8, z)])
        if i:
            space.add_line((x-4, 0), (x, 0))
    path = tmp_path / "budget.dxf"
    doc.saveas(path)
    trace = tmp_path / "budget.jsonl"
    args = ["--layout", "Model", "--no-rotate", "--limit", "100"]
    result = invoke(path, *args, command="loops", CADPEEK_TRACE_JSONL=str(trace))
    assert result == invoke(path, *args, command="loops", CADPEEK_POLYGONIZER="legacy")
    assert result["returned"] == result["total"] == 70
    assert result["total_net_area"] == pytest.approx(70 * 64)
    assert all(row["measurement"]["source_records"] == 4 for row in result["loops"])
    events = [json.loads(line) for line in trace.read_text().splitlines()]
    retry, = [e["data"] for e in events if e["node"] == "topo.polygonizer_retry"]
    assert retry == {"groups": 70, "oversize": 0, "over_budget": 6}
    decision, = [e["data"] for e in events if e["node"] == "topo.polygonizer"]
    assert decision["used"] == "mixed"
    assert decision["library_edges"] == 256 and decision["legacy_edges"] == 24


@pytest.mark.parametrize("case,areas,net", [
    ("branches", [6., 18., 18., 54.], 96.),
    ("bridge", [4., 8.], 12.),
    ("nested", [96., 256.], 160.),
    ("dangles", [16.], 16.),
    ("moved", [8 * math.pi], 8 * math.pi),
])
def test_polygonizer_after_pruning(tmp_path, case, areas, net):
    doc = ezdxf.new("R2010", units=4)
    space = doc.modelspace()
    if case == "branches":
        ring(space, [(0, 0), (12, 0), (12, 8), (0, 8)])
        space.add_line((3, -1), (3, 9))
        space.add_line((-1, 2), (13, 2))
    elif case == "bridge":
        ring(space, [(8, 0), (10, 0), (10, 2), (8, 2)])
        ring(space, [(0, 0), (4, 0), (4, 2), (0, 2)])
        space.add_line((4, 0), (8, 0))
    elif case == "nested":
        ring(space, [(-2, -2), (14, -2), (14, 14), (-2, 14)])
        ring(space, [(0, 0), (12, 0), (12, 8), (0, 8)])
        space.add_line((-2, 0), (0, 0))
    elif case == "moved":
        space.add_arc((0, 0), 4, 0, 180)
        space.add_line((-4, 0), (4, 1e-7))
    else:
        ring(space, [(0, 0), (4, 0), (4, 4), (0, 4)])
        space.add_lwpolyline([(4+i, 0) for i in range(4102)])
    path = tmp_path / "plan.dxf"
    doc.saveas(path)
    for command in ("loops", "measure", "audit"):
        trace = tmp_path / f"{command}.jsonl"
        result = invoke(path, "--layout", "Model", "--no-rotate", command=command,
                        CADPEEK_TRACE_JSONL=str(trace))
        legacy = invoke(path, "--layout", "Model", "--no-rotate", command=command,
                        CADPEEK_POLYGONIZER="legacy")
        assert result == legacy
        suffix = "_cad" if command == "audit" else ""
        assert result["total_net_area" + suffix] == pytest.approx(net, abs=1e-6)
        if command == "loops":
            assert sorted(f["area"] for f in result["loops"]) == pytest.approx(areas, abs=1e-6)
        events = [e["data"] for e in map(json.loads, trace.read_text().splitlines())
                  if e["node"] == "topo.polygonizer"]
        assert events
        assert all(e["used"] == "geo-polygonize-core" for e in events)
        if case == "nested":
            checks = [e["data"] for e in map(json.loads, trace.read_text().splitlines())
                      if e["node"] == "topo.polygonizer_verified"]
            assert checks and all(e["nested"] == 1 for e in checks)
        if case == "dangles":
            assert all(e["input_edges"] > 4096 and e["edges"] == 4 for e in events)
        if case == "moved":
            assert all(e["moved"] == 2 for e in events)
            assert result["area_certainty"] == "approximate"


@pytest.mark.parametrize("reverse", [False, True])
@pytest.mark.parametrize("case", ["point_contact", "pre_split", "six_rays", "nested_islands"])
def test_verified_junctions_and_nested_boundaries(tmp_path, case, reverse):
    from shapely.geometry import LineString, Polygon
    from shapely.ops import polygonize_full, unary_union

    doc = ezdxf.new("R2010", units=4)
    model = doc.modelspace()
    lines = []

    def chain(points):
        if reverse:
            points = points[::-1]
        for a, b in pairwise(points):
            model.add_line(a, b)
            lines.append(LineString([a, b]))

    def square(x, y, width):
        chain([(x, y), (x + width, y), (x + width, y + width), (x, y + width), (x, y)])

    square(0, 0, 12)
    if case == "point_contact":
        square(12, 12, 3)
        degree, net = 4, 153
    elif case == "pre_split":
        chain([(0, 6), (6, 6), (12, 6)])
        chain([(6, 0), (6, 6), (6, 12)])
        degree, net = 4, 144
    elif case == "six_rays":
        for a, b in [((0, 0), (12, 12)), ((0, 12), (12, 0)), ((0, 6), (12, 6))]:
            chain([a, (6, 6), b])
        degree, net = 6, 144
    else:
        square(2, 2, 8)
        square(4, 4, 4)
        # Bridges connect the three shells before dangle/bridge removal.
        chain([(0, 6), (2, 6)])
        chain([(2, 6), (4, 6)])
        degree, net = 2, 96
    polygons, cuts, dangles, invalid = polygonize_full(unary_union(lines))
    assert dangles.is_empty and invalid.is_empty
    assert len(cuts.geoms) == (2 if case == "nested_islands" else 0)
    expected = sorted(Polygon(p.exterior).area for p in polygons.geoms)
    assert sum(expected) == (224 if case == "nested_islands" else net)
    path = tmp_path / "junction.dxf"
    doc.saveas(path)
    for action in ("measure", "loops", "audit"):
        trace = tmp_path / f"{action}.jsonl"
        args = ["--no-rotate", "--layout", "Model"]
        data = invoke(path, *args, command=action, CADPEEK_TRACE_JSONL=str(trace))
        assert data == invoke(path, *args, command=action, CADPEEK_POLYGONIZER="legacy")
        assert data["total_net_area_cad" if action == "audit" else "total_net_area"] == pytest.approx(net)
        records = [json.loads(line) for line in trace.read_text().splitlines()]
        events = [row["data"] for row in records if row["node"] == "topo.polygonizer"]
        checks = [row["data"] for row in records if row["node"] == "topo.polygonizer_verified"]
        assert events and len(checks) == len(events)
        assert all(e["used"] == "geo-polygonize-core" and e["faces"] == len(expected) for e in events)
        assert all(c["max_degree"] == degree for c in checks)
        if case == "nested_islands":
            assert all(c["nested"] == 2 for c in checks)
        else:
            assert all(c["unpaired_junctions"] == 1 for c in checks)
        if action == "loops":
            assert sorted(r["area"] for r in data["loops"]) == pytest.approx(expected)
            assert all(r["measurement"]["sample_source_ref"] for r in data["loops"])


@pytest.mark.parametrize("angle", [0, 27, 45, 64])
def test_layer_spline_partition_without_trace(tmp_path, monkeypatch, angle):
    doc = ezdxf.new("R2010", units=4)
    doc.layers.add("CUT")
    block = doc.blocks.new("FACES")
    block.add_open_spline([(0, 25), (50, -25), (100, 25)], degree=2)
    block.add_line((0, 25), (100, 25))
    block.add_line((50, -5), (50, 30))
    # Force an isolated layer job. Rotation makes adjacent faces overlap in bbox.
    block.add_line((-2, 10), (102, 10), dxfattribs={"layer": "CUT"})
    doc.modelspace().add_blockref("FACES", (0, 0), dxfattribs={"rotation": angle})
    path = tmp_path / "partition.dxf"
    doc.saveas(path)
    for name in ("MAIYULAO_TRACE_JSONL", "CADPEEK_TRACE_JSONL"):
        monkeypatch.delenv(name, raising=False)
    args = (path, "--layout", "Model", "--no-rotate")
    plain = invoke(*args, RAYON_NUM_THREADS="1")
    trace = tmp_path / "layers.jsonl"
    traced = invoke(*args, MAIYULAO_TRACE_JSONL=str(trace), RAYON_NUM_THREADS="1")
    assert any(e["node"] == "area.loops_summary" and e["data"]["restitch_layers"] > 0
               for e in map(json.loads, trace.read_text().splitlines()))
    assert plain["by_layer"] == traced["by_layer"]
    assert plain["by_layer"] == invoke(*args, "--only", "layer-areas")["by_layer"]
    assert plain["by_layer"] == invoke(*args, RAYON_NUM_THREADS="8")["by_layer"]
    areas = {row["layer"]: row["closed_area"] for row in plain["by_layer"]}
    # Area between y = (x - 50)^2 / 100 and y = 25.
    assert areas["0"] == plain["total_net_area"] == pytest.approx(2 * 100 * 25 / 3)
    assert areas["CUT"] == 0


@pytest.mark.parametrize("kind", ["lw", "classic", "mixed", "duplicate"])
@pytest.mark.parametrize("sx,sy,angle,reverse", [
    (1, 1, 0, False), (-2, 3, 27, True), (1.25, -.75, 43, False),
])
def test_polyline_spline_hidden_face(tmp_path, kind, sx, sy, angle, reverse):
    doc = ezdxf.new("R2010", units=4)
    block = doc.blocks.new("CONTACT")
    block.add_open_spline([(0, 25), (50, -25), (100, 25)], degree=2)
    # Both roots lie between samples. A preceding arc changes chord numbering.
    pts = [(-10, -4), (0, -1.0091), (100, .9909), (110, -3)]
    if reverse:
        pts.reverse()
    if kind == "classic":
        block.add_polyline2d(pts)
    else:
        if kind == "duplicate":
            pts.insert(1, pts[1])
        poly = block.add_lwpolyline(pts)
        if kind in ("mixed", "duplicate"):
            poly[0] = (*pts[0], 0, 0, .1)
    doc.modelspace().add_blockref("CONTACT", (140, -30), dxfattribs={
        "xscale": sx, "yscale": sy, "rotation": angle})
    path = tmp_path / "polyline.dxf"
    doc.saveas(path)
    expected = 4 / 3 * 100**2 * .003**3 * abs(sx * sy)
    for command in ("loops", "measure", "audit"):
        trace = tmp_path / f"{command}.jsonl"
        data = invoke(path, "--layout", "Model", "--no-rotate", command=command,
                      CADPEEK_TRACE_JSONL=str(trace))
        suffix = "_cad" if command == "audit" else ""
        for key in ("total_net_area", "total_gross_area"):
            assert data[key + suffix] == pytest.approx(expected, rel=1e-7)
        if command == "loops":
            assert data["total"] == 1
            evidence = data["loops"][0]["measurement"]
            assert evidence["sample_source_ref"]
            assert evidence["sampled_outer_area"] + evidence["area_correction"] == pytest.approx(
                expected, rel=1e-7)
        events = [json.loads(s) for s in trace.read_text().splitlines()]
        roots = [e["data"] for e in events if e["node"] == "topo.line_spline_roots"]
        assert roots
        for e in roots:
            assert e["chord"] > 1 if kind in ("mixed", "duplicate") else e["chord"] == 1
            assert e["max_residual"] <= e["eps"]
            assert [t for _, t in e["hits"]] == pytest.approx([.507, .513])
            assert [u for u, _ in e["hits"]] == pytest.approx(
                [.493, .487] if reverse else [.507, .513])
        assert any(e["node"] == "topo.polygonizer" and e["data"]["used"] == "geo-polygonize-core"
                   and e["data"]["faces"] == 1 for e in events)


@pytest.mark.parametrize("bulge,height", [(1e-10, 0), (1e-8, 0), (.1, 0), (0, 1)])
def test_polyline_spline_excludes_curved_or_elevated_edges(tmp_path, bulge, height):
    doc = ezdxf.new("R2010", units=4)
    space = doc.modelspace()
    space.add_open_spline([(0, 25), (50, -25), (100, 25)], degree=2)
    space.add_lwpolyline([(0, -1.0091, bulge), (100, .9909, 0)],
                         format="xyb", dxfattribs={"elevation": height})
    path = tmp_path / "guard.dxf"
    doc.saveas(path)
    trace = tmp_path / "trace.jsonl"
    invoke(path, "--layout", "Model", "--no-rotate", command="loops",
           CADPEEK_TRACE_JSONL=str(trace))
    events = [json.loads(s) for s in trace.read_text().splitlines()]
    assert not any(e["node"] == "topo.line_spline_split" for e in events)
    if height:
        assert any(e["node"] == "topo.line_spline_fallback" and
                   e["data"]["reason"] == "different_planes" for e in events)


@pytest.mark.parametrize("center", [0.5, 0.51])
@pytest.mark.parametrize("sx,sy,rotation,reverse", [
    (1, 1, 0, False), (-2, 3, 0, True), (1, 1, 35, True), (2, -1, 17, False),
])
def test_close_line_spline_roots(tmp_path, center, sx, sy, rotation, reverse):
    doc = ezdxf.new("R2010", units=4)
    space = doc.blocks.new("CURVE")
    # y_line - y_curve = 100 * (.003**2 - (t - center)**2), x = 100*t.
    spline = [(0, 25), (50, -25), (100, 25)]
    intercept = .0009 + 25 - 100 * center**2
    line = [(0, intercept), (100, intercept + 200 * (center - .5))]
    space.add_open_spline(spline[::-1] if reverse else spline, degree=2)
    space.add_line(*line[::-1])
    doc.modelspace().add_blockref("CURVE", (140, -30), dxfattribs={
        "xscale": sx, "yscale": sy, "rotation": rotation})
    path = tmp_path / "crossings.dxf"
    doc.saveas(path)
    expected = 4 / 3 * 100**2 * .003**3 * abs(sx * sy)
    for command in ("loops", "measure", "audit"):
        trace = tmp_path / f"{command}.jsonl"
        result = invoke(path, "--layout", "Model", "--no-rotate", command=command,
                        CADPEEK_TRACE_JSONL=str(trace))
        suffix = "_cad" if command == "audit" else ""
        assert result["total_net_area" + suffix] == pytest.approx(expected, rel=1e-6)
        with trace.open() as stream:
            events = [e["data"] for e in map(json.loads, stream)
                      if e["node"] == "topo.line_spline_roots"]
        assert events
        for e in events:
            assert e["max_residual"] <= e["eps"]
            assert [t for _, t in e["hits"]] == pytest.approx([
                (1-center if reverse else center) + dt for dt in (-.003, .003)])
        if command == "loops":
            assert result["total"] == 1
        if command == "measure":
            assert result["area_certainty"].lower() == "approximate"


@pytest.mark.parametrize("height", [.001, .002, .005, .01])
@pytest.mark.parametrize("sx,sy,angle,reverse", [
    (1, 1, 0, False), (-2, 3, 27, True), (1.25, -0.75, 43, False),
])
def test_weighted_arc_cap(tmp_path, height, sx, sy, angle, reverse):
    doc = ezdxf.new("R2010", units=4)
    block = doc.blocks.new("CAP")
    # A rational quadratic quarter-circle. The line removes a cap of known height.
    r = 100
    controls = [(r, 0), (r, r), (0, r)]
    block.add_rational_spline(controls[::-1] if reverse else controls,
                              weights=[1, math.sqrt(.5), 1], degree=2)
    s = (r - height) * math.sqrt(2)
    block.add_line((s, 0), (0, s))
    doc.modelspace().add_blockref("CAP", (140, -30), dxfattribs={
        "xscale": sx, "yscale": sy, "rotation": angle})
    path = tmp_path / "cap.dxf"
    doc.saveas(path)
    half = math.acos(1 - height / r)
    expected = r**2 * (half - math.sin(half) * math.cos(half)) * abs(sx * sy)
    for command in ("loops", "measure", "audit"):
        trace = tmp_path / f"{command}.jsonl"
        result = invoke(path, "--layout", "Model", "--no-rotate", command=command,
                        CADPEEK_TRACE_JSONL=str(trace))
        legacy = invoke(path, "--layout", "Model", "--no-rotate", command=command,
                        CADPEEK_POLYGONIZER="legacy")
        assert legacy == result
        suffix = "_cad" if command == "audit" else ""
        for k in ("total_net_area", "total_gross_area"):
            assert result[k + suffix] == pytest.approx(expected, rel=1e-7, abs=1e-13)
        assert result["area_certainty"].lower() == "approximate"
        if command == "loops":
            assert result["total"] == 1
            if sx == sy == 1:
                perimeter = 2 * r * (half + math.sin(half))
                assert result["loops"][0]["perimeter"] == pytest.approx(perimeter, rel=1e-7)
        events = [json.loads(line) for line in trace.read_text().splitlines()]
        roots = [e["data"] for e in events if e["node"] == "topo.line_spline_roots"]
        assert roots and all(len(e["hits"]) == 2 and e["max_residual"] <= e["eps"] for e in roots)
        assert any(e["node"] == "topo.line_spline_split" and e["data"]["chords"] > 2 for e in events)
        assert any(e["node"] == "topo.polygonizer" and e["data"]["used"] == "geo-polygonize-core"
                   and e["data"]["faces"] == 1 for e in events)


@pytest.mark.parametrize("degree", [2, 3])
@pytest.mark.parametrize("weight", [1., 1.5])
@pytest.mark.parametrize("width", [.003, .015, .037, .073, .117])
@pytest.mark.parametrize("sx,sy,angle,reverse,polyline", [
    (1, 1, 0, False, False), (-2, 1.5, 37, True, False), (1.25, -.75, 17, False, True),
])
def test_line_contacts_across_knots(tmp_path, degree, weight, width, sx, sy, angle, reverse, polyline):
    # Join two Bezier pieces of (100*s, 100*(s-.5)^2) at s=.5.
    # A geometric weight progression only changes the parameter on each piece.
    doc = ezdxf.new("R2010", units=4)
    block = doc.blocks.new("TWO_SPANS")
    points = ([(0, 25), (25, 0), (50, 0), (75, 0), (100, 25)] if degree == 2 else
              [(0, 25), (50/3, 25/3), (100/3, 0), (50, 0),
               (200/3, 0), (250/3, 25/3), (100, 25)])
    knots = [0.] * (degree+1) + [.5] * degree + [1.] * (degree+1)
    weights = [weight**i for i in range(len(points))]
    if reverse:
        points.reverse()
        weights.reverse()
    if weight == 1:
        block.add_open_spline(points, degree=degree, knots=knots)
    else:
        block.add_rational_spline(points, weights=weights, degree=degree, knots=knots)
    y = 100 * width**2
    if polyline:
        block.add_lwpolyline([(-10, -10), (-10, y), (110, y)])
    else:
        block.add_line((110, y), (-10, y))
    doc.modelspace().add_blockref("TWO_SPANS", (140, -30), dxfattribs={
        "xscale": sx, "yscale": sy, "rotation": angle})
    path = tmp_path / "knots.dxf"
    doc.saveas(path)
    expected = 4/3 * 10000 * width**3 * abs(sx * sy)
    args = ["--layout", "Model", "--no-rotate"]
    for action in ("loops", "measure", "audit"):
        trace = tmp_path / f"{action}.jsonl"
        result = invoke(path, *args, command=action, CADPEEK_TRACE_JSONL=str(trace))
        suffix = "_cad" if action == "audit" else ""
        for field in ("total_net_area", "total_gross_area"):
            assert result[field + suffix] == pytest.approx(expected, rel=1e-6, abs=1e-15)
        assert result == invoke(path, *args, command=action, CADPEEK_POLYGONIZER="legacy")
        if action == "loops":
            assert result["total"] == 1
            assert result["loops"][0]["measurement"]["sample_source_ref"]
        events = [json.loads(line) for line in trace.read_text().splitlines()]
        pairs = [e["data"] for e in events if e["node"] == "topo.line_spline_join"]
        assert pairs
        for pair in pairs:
            assert pair["residual"] <= pair["eps"]
            local = [1 - 2 * width, 2 * width]
            ratio = 1 / weight if reverse else weight
            assert pair["parameters"] == pytest.approx([s / (ratio + (1-ratio)*s) for s in local])
        assert any(e["node"] == "topo.polygonizer" and e["data"]["used"] == "geo-polygonize-core"
                   and e["data"]["faces"] == 1 for e in events)


@pytest.mark.parametrize("degree", [2, 3])
@pytest.mark.parametrize("weight", [1., 1.25])
@pytest.mark.parametrize("middle", [1, 2, 4])
@pytest.mark.parametrize("sx,sy,angle,reverse", [(1, 1, 0, False), (-2, 1.5, 37, True)])
def test_line_contacts_through_whole_spans(tmp_path, degree, weight, middle, sx, sy, angle, reverse):
    # Subdivide the same parabola without changing the reference area.
    doc = ezdxf.new("R2010", units=4)
    block = doc.blocks.new("MULTI")
    breaks = [0.] + [.45 + .1*i/middle for i in range(middle+1)] + [1.]
    points = [(0, 25)]
    for a, b in pairwise(breaks):
        for j in range(1, degree + 1):
            x = a + (b-a)*j/degree
            y = (a-.5)**2 + 2*(a-.5)*(b-a)*j/degree + (b-a)**2*j*(j-1)/(degree*(degree-1))
            points.append((100*x, 100*y))
    knots = [0.] + [s for s in breaks for _ in range(degree)] + [1.]
    weights = [weight**i for i in range(len(points))]
    if reverse:
        points.reverse()
        weights.reverse()
    block.add_rational_spline(points, weights=weights, degree=degree, knots=knots)
    block.add_line((110, 1.44), (-10, 1.44))
    doc.modelspace().add_blockref("MULTI", (140, -30), dxfattribs={
        "xscale": sx, "yscale": sy, "rotation": angle})
    path = tmp_path / "multi.dxf"
    doc.saveas(path)
    args = ["--layout", "Model", "--no-rotate"]
    expected = 4/3 * 10000 * .12**3 * abs(sx * sy)
    for action in ("loops", "measure", "audit"):
        trace = tmp_path / f"{action}.jsonl"
        result = invoke(path, *args, command=action, CADPEEK_TRACE_JSONL=str(trace))
        suffix = "_cad" if action == "audit" else ""
        assert result["total_net_area" + suffix] == pytest.approx(expected, rel=1e-6)
        assert result["total_gross_area" + suffix] == pytest.approx(expected, rel=1e-6)
        assert result == invoke(path, *args, command=action, CADPEEK_POLYGONIZER="legacy")
        if action == "loops":
            assert result["total"] == 1
            assert result["loops"][0]["measurement"]["sample_source_ref"]
        events = [json.loads(line) for line in trace.read_text().splitlines()]
        joins = [e["data"] for e in events if e["node"] == "topo.line_spline_join"]
        assert joins
        ratio = 1 / weight if reverse else weight
        for join in joins:
            assert join["spans"] == [0, middle + 1]
            assert join["residual"] <= join["eps"]
            assert join["parameters"] == pytest.approx(
                [t/(ratio+(1-ratio)*t) for t in (.38/.45, .07/.45)])


@pytest.mark.parametrize("case", ["touch", "fold", "cross"])
def test_line_contacts_reject_unverified_middle(tmp_path, case):
    doc = ezdxf.new("R2010", units=4)
    model = doc.modelspace()
    control = {"touch": (50, 2), "fold": (70, 0), "cross": (50, 4)}[case]
    model.add_open_spline([(0, 4), (20, 0), (40, 0), control, (60, 0), (80, 0), (100, 4)],
                          degree=2, knots=[0, 0, 0, .3, .3, .7, .7, 1, 1, 1])
    model.add_line((0, 1), (100, 1))
    path = tmp_path / "unverified.dxf"
    doc.saveas(path)
    trace = tmp_path / "events.jsonl"
    invoke(path, "--layout", "Model", "--no-rotate", command="loops", CADPEEK_TRACE_JSONL=str(trace))
    events = [json.loads(line) for line in trace.read_text().splitlines()]
    assert not any(e["node"] == "topo.line_spline_join" for e in events)
    assert any(e["node"] == "topo.line_spline_fallback"
               and e["data"]["reason"] == "unverified_middle_span" for e in events)


def test_shared_knot_line_keeps_independent_pairs(tmp_path):
    doc = ezdxf.new("R2010", units=4)
    space = doc.modelspace()
    for x in (0, 150, 400):
        space.add_open_spline([(x, 25), (x+25, 0), (x+50, 0), (x+75, 0), (x+100, 25)],
                              degree=2, knots=[0, 0, 0, .5, .5, 1, 1, 1])
    space.add_line((-10, .25), (260, .25))
    space.add_line((390, .25), (510, .25))
    path = tmp_path / "shared.dxf"
    doc.saveas(path)
    trace = tmp_path / "shared.jsonl"
    result = invoke(path, "--layout", "Model", "--no-rotate", command="loops",
                    CADPEEK_TRACE_JSONL=str(trace))
    events = [json.loads(line) for line in trace.read_text().splitlines()]
    assert sum(e["node"] == "topo.line_spline_fallback" and e["data"]["reason"] == "shared_join_line"
               for e in events) == 2
    assert sum(e["node"] == "topo.line_spline_join" for e in events) == 1
    assert result["total"] == 3
    independent, = [loop for loop in result["loops"] if loop["centroid"][0] > 390]
    assert independent["area"] == pytest.approx(5/3, rel=1e-6)


@pytest.mark.parametrize("case", ["separate", "finite", "height", "tangent", "fold", "weight"])
def test_line_contacts_reject_unverified_join(tmp_path, case):
    doc = ezdxf.new("R2010", units=4)
    space = doc.modelspace()
    points = [(0, 25), (25, 0), (50, 0), (20 if case == "fold" else 75, 0), (100, 25)]
    weights = [1, 1, 1, .05 if case == "weight" else 1, 1]
    space.add_rational_spline(points, weights=weights, degree=2, knots=[0, 0, 0, .5, .5, 1, 1, 1])
    y = 0 if case == "tangent" else .25
    z = int(case == "height")
    if case == "separate":
        space.add_lwpolyline([(0, y), (50, y), (100, y)])
    else:
        space.add_line((0, y, z), (50 if case == "finite" else 100, y, z))
    path = tmp_path / "guard.dxf"
    doc.saveas(path)
    trace = tmp_path / "guard.jsonl"
    invoke(path, "--layout", "Model", "--no-rotate", command="loops", CADPEEK_TRACE_JSONL=str(trace))
    nodes = [json.loads(line)["node"] for line in trace.read_text().splitlines()]
    assert "topo.line_spline_candidates" in nodes
    assert "topo.line_spline_join" not in nodes
    assert "topo.line_spline_split" not in nodes


@pytest.mark.parametrize("case", ["fold", "outside_fold", "weight", "extent", "height"])
def test_weighted_crossing_fallback(tmp_path, case):
    doc = ezdxf.new("R2010", units=4)
    space = doc.modelspace()
    weight = .05 if case == "weight" else .5
    x = {"fold": 20000, "outside_fold": 125}.get(case, 50)
    space.add_rational_spline([(0, 25), (x, -25 / weight), (100, 25)],
                              weights=[1, weight, 1], degree=2)
    y = 10 if case == "extent" else .0009
    z = int(case == "height")
    space.add_line((-50, y, z), (max(x, 150), y, z))
    path = tmp_path / "fallback.dxf"
    doc.saveas(path)
    trace = tmp_path / "trace.jsonl"
    result = invoke(path, "--layout", "Model", "--no-rotate", command="loops",
                    CADPEEK_TRACE_JSONL=str(trace))
    events = [json.loads(line) for line in trace.read_text().splitlines()]
    if case == "outside_fold":
        # With t = .5 + s, y(t) = 100*s^2/(.75+s^2). Independently
        # integrate the area between the curve and its horizontal chord.
        from numpy import linspace
        half = math.sqrt(.75 * y / (100 - y))
        s = linspace(-half, half, 8193)
        t = .5 + s
        xs = (x*t*(1-t) + 100*t**2) / (.75 + s**2)
        dy = y - 100*s**2 / (.75 + s**2)
        area = ((dy[1:] + dy[:-1]) * (xs[1:] - xs[:-1])).sum() / 2
        assert result["total"] == 1
        assert result["total_net_area"] == pytest.approx(area, rel=1e-7)
        assert any(e["node"] == "topo.line_spline_split" for e in events)
        return
    assert not any(e["node"] == "topo.line_spline_split" for e in events)
    reason = "different_planes" if case == "height" else "weighted_span_guard"
    assert any(e["node"] == "topo.line_spline_fallback" and e["data"]["reason"] == reason
               for e in events)


@pytest.mark.parametrize("width", [.003, .007, .01, .015, .02])
def test_line_spline_three_crossings(tmp_path, width):
    doc = ezdxf.new("R2018", units=4)
    space = doc.modelspace()
    # y - .2*x = 100*((t-.5)**3 - width**2*(t-.5)), x = 100*t.
    a = -.125 + .5 * width**2
    b = .95 - width**2
    space.add_open_spline([(0, 100*a), (100/3, 100*(a+b/3)),
                           (200/3, 100*(a+2*b/3-.5)), (100, 100*(a+b-.5))], degree=3)
    space.add_line((0, 0), (100, 20))
    path = tmp_path / "cubic.dxf"
    doc.saveas(path)
    for command in ("loops", "measure", "audit"):
        trace = tmp_path / f"{command}.jsonl"
        result = invoke(path, "--layout", "Model", "--no-rotate", command=command,
                        CADPEEK_TRACE_JSONL=str(trace))
        legacy = invoke(path, "--layout", "Model", "--no-rotate", command=command,
                        CADPEEK_POLYGONIZER="legacy")
        assert legacy == result
        expected = 5000 * width**4
        suffix = "_cad" if command == "audit" else ""
        for key in ("total_net_area", "total_gross_area"):
            assert result[key + suffix] == pytest.approx(expected, rel=1e-6, abs=1e-15)
        if command == "loops":
            assert result["total"] == 2
            for loop in result["loops"]:
                assert loop["area"] == pytest.approx(expected / 2, rel=1e-6, abs=1e-15)
        events = [json.loads(s) for s in trace.read_text().splitlines()]
        roots = [e["data"] for e in events if e["node"] == "topo.line_spline_roots"]
        assert roots
        for row in roots:
            assert [t for u, t in row["hits"]] == pytest.approx([.5-width, .5, .5+width])
            assert row["max_residual"] <= row["eps"]
        assert any(e["node"] == "topo.polygonizer" and e["data"]["used"] == "geo-polygonize-core"
                   and e["data"]["faces"] == 2 for e in events)


@pytest.mark.parametrize("k", [1.25, 1.5, 2.])
@pytest.mark.parametrize("width", [.003, .007, .015, .03, .06])
@pytest.mark.parametrize("sx,sy,angle,reverse,polyline", [
    (1, 1, 0, False, False), (-2, 1.5, 37, True, False), (1.25, -.75, 17, False, True),
])
def test_weighted_cubic_three_crossings(tmp_path, k, width, sx, sy, angle, reverse, polyline):
    # Geometric weights reparameterize the same cubic by s = k*t/(1-t+k*t).
    # x=100*s, y=100*((s-.5)**3 - width**2*(s-.5)). Each lobe integrates independently.
    doc = ezdxf.new("R2010", units=4)
    block = doc.blocks.new("CUBIC")
    a = -.125 + .5 * width**2
    b = .75 - width**2
    points = [(0, 100*a), (100/3, 100*(a+b/3)), (200/3, 100*(a+2*b/3-.5)), (100, 100*(a+b-.5))]
    weights = [k**i for i in range(4)]
    if reverse:
        points.reverse()
        weights.reverse()
    block.add_rational_spline(points, weights=weights, degree=3)
    if polyline:
        block.add_lwpolyline([(-10, -1), (0, 0), (100, 0)])
    else:
        block.add_line((100, 0), (0, 0))
    doc.modelspace().add_blockref("CUBIC", (140, -30), dxfattribs={
        "xscale": sx, "yscale": sy, "rotation": angle})
    path = tmp_path / "cubic.dxf"
    doc.saveas(path)
    parameters = [s / (k + (1-k)*s) for s in (.5-width, .5, .5+width)]
    if reverse:
        parameters = [1-t for t in reversed(parameters)]
    expected = 5000 * width**4 * abs(sx * sy)
    for action in ("loops", "measure", "audit"):
        trace = tmp_path / f"{action}.jsonl"
        args = ["--layout", "Model", "--no-rotate"]
        data = invoke(path, *args, command=action, CADPEEK_TRACE_JSONL=str(trace))
        assert data == invoke(path, *args, command=action, CADPEEK_POLYGONIZER="legacy")
        suffix = "_cad" if action == "audit" else ""
        for field in ("total_net_area", "total_gross_area"):
            assert data[field + suffix] == pytest.approx(expected, rel=1e-6, abs=1e-15)
        if action == "loops":
            assert data["total"] == 2
            for row in data["loops"]:
                assert row["area"] == pytest.approx(expected / 2, rel=1e-6, abs=1e-15)
                assert row["measurement"]["sample_source_ref"]
        events = [json.loads(line) for line in trace.read_text().splitlines()]
        roots = [e["data"] for e in events if e["node"] == "topo.line_spline_roots"]
        assert roots
        for record in roots:
            assert record["max_residual"] <= record["eps"]
            assert [t for _, t in record["hits"]] == pytest.approx(parameters, abs=1e-8)
        assert any(e["node"] == "topo.polygonizer" and e["data"]["used"] == "geo-polygonize-core"
                   and e["data"]["faces"] == 2 for e in events)


@pytest.mark.parametrize("degree", [2, 3])
@pytest.mark.parametrize("weight", [1., 1.5])
@pytest.mark.parametrize("width", [.003, .015, .037, .073, .117])
@pytest.mark.parametrize("sx,sy,angle,reverse,polyline", [
    (1, 1, 0, False, False), (-2, 1.5, 37, True, False), (1.25, -.75, 17, False, True),
])
def test_line_contacts_across_samples(tmp_path, degree, weight, width, sx, sy, angle, reverse, polyline):
    doc = ezdxf.new("R2010", units=4)
    block = doc.blocks.new("CURVE")
    if degree == 2:
        # x=250*s-150*s^2 folds outside the cap. The odd part of dx/ds
        # about .5 integrates to zero against the symmetric parabola.
        points = [(0, 25), (125, -25), (100, 25)]
        y = 100 * width**2
        area = 4/3 * 10000 * width**3
    else:
        a = -.125 + .5*width**2
        b = .75 - width**2
        points = [(0, 100*a), (100/3, 100*(a+b/3)), (200/3, 100*(a+2*b/3-.5)), (100, 100*(a+b-.5))]
        y = 0
        area = 5000 * width**4
    weights = [weight**j for j in range(degree+1)]
    if reverse:
        points.reverse()
        weights.reverse()
    if weight == 1:
        block.add_open_spline(points, degree=degree)
    else:
        block.add_rational_spline(points, weights=weights, degree=degree)
    if polyline:
        block.add_lwpolyline([(-15, -9), (-10, y), (125, y)])
    else:
        block.add_line((125, y), (-10, y))
    doc.modelspace().add_blockref("CURVE", (140, -30), dxfattribs={
        "xscale": sx, "yscale": sy, "rotation": angle})
    path = tmp_path / "contacts.dxf"
    doc.saveas(path)
    stations = [.5-width, .5+width] if degree == 2 else [.5-width, .5, .5+width]
    params = [s / (weight + (1-weight)*s) for s in stations]
    if reverse:
        params = [1-t for t in reversed(params)]
    expected = area * abs(sx*sy)
    for action in ("loops", "measure", "audit"):
        trace = tmp_path / f"{action}.jsonl"
        args = ["--layout", "Model", "--no-rotate"]
        result = invoke(path, *args, command=action, CADPEEK_TRACE_JSONL=str(trace))
        assert result == invoke(path, *args, command=action, CADPEEK_POLYGONIZER="legacy")
        suffix = "_cad" if action == "audit" else ""
        for field in ("total_net_area", "total_gross_area"):
            assert result[field + suffix] == pytest.approx(expected, rel=1e-6, abs=1e-15)
        if action == "loops":
            assert result["total"] == degree-1
            for loop in result["loops"]:
                assert loop["area"] == pytest.approx(expected / (degree-1), rel=1e-6, abs=1e-15)
                assert loop["measurement"]["sample_source_ref"]
        events = [json.loads(line) for line in trace.read_text().splitlines()]
        hits = [e["data"] for e in events if e["node"] == "topo.line_spline_roots"]
        assert hits
        for hit in hits:
            assert hit["max_residual"] <= hit["eps"]
            assert [t for _, t in hit["hits"]] == pytest.approx(params, abs=1e-8)


@pytest.mark.parametrize("case", ["touch", "height", "short", "gap"])
def test_line_spline_no_speculative_split(tmp_path, case):
    doc = ezdxf.new("R2010", units=4)
    space = doc.modelspace()
    space.add_open_spline([(0, 25), (50, -25), (100, 25)], degree=2)
    h = -1.01 + (0 if case == "touch" else .0009)
    z = int(case == "height")
    end = 48 if case == "short" else 100
    space.add_line((0, h, z), (end, h + .02*end, z))
    path = tmp_path / "excluded.dxf"
    doc.saveas(path)
    trace = tmp_path / "trace.jsonl"
    args = ["--gap-tol", "0.00001"] if case == "gap" else []
    result = invoke(path, "--layout", "Model", "--no-rotate", *args, command="loops",
                    CADPEEK_TRACE_JSONL=str(trace))
    assert result["total"] == 0
    with trace.open() as stream:
        assert all(e["node"] != "topo.line_spline_split" for e in map(json.loads, stream))


@pytest.mark.parametrize("case", ["parabola", "reverse", "arc", "duplicate", "split", "height", "gap"])
def test_spline_chord_polygonizer(tmp_path, case):
    doc = ezdxf.new("R2010", units=4)
    space = doc.modelspace()
    controls = [(-4, 0, 0), (0, 6, 0), (4, 0, 0)]
    if case == "reverse":
        controls.reverse()
    space.add_open_spline(controls, degree=2)
    if case == "arc":
        space.add_arc((0, 0), 4, 180, 360)
    else:
        z = int(case == "height")
        space.add_line((4, 0, z), (-4, 1e-7 if case == "gap" else 0, z))
    if case == "duplicate":
        space.add_open_spline(controls, degree=2)
    if case == "split":
        space.add_line((1.234, -1), (1.234, 6))
    path = tmp_path / "spline.dxf"
    doc.saveas(path)
    fallback = {"height": "different_planes"}.get(case)
    for command in ("measure", "loops", "audit"):
        trace = tmp_path / f"{command}.jsonl"
        result = invoke(path, "--no-rotate", "--layout", "Model", command=command,
                        CADPEEK_TRACE_JSONL=str(trace))
        legacy = invoke(path, "--no-rotate", "--layout", "Model", command=command,
                        CADPEEK_POLYGONIZER="legacy")
        assert result == legacy
        with trace.open() as records:
            events = [e["data"] for e in map(json.loads, records) if e["node"] == "topo.polygonizer"]
        assert events
        if fallback:
            assert all(e["used"] == "legacy" and e["reason"] == fallback for e in events), events
            continue
        assert all(e["used"] == "geo-polygonize-core" and e["spline_chords"] > 0
                   for e in events), events
        if case == "duplicate" and command == "loops":
            assert result["loops"][0]["measurement"]["source_records"] == 2*events[0]["spline_chords"] + 1
        if case == "gap":
            assert all(e["moved"] == 2 for e in events)
            if command == "loops":
                evidence = result["loops"][0]["endpoint_cluster"]
                assert evidence["moved_edges"] == 2
                assert evidence["sample"]["source_ref"]
        if command == "measure":
            assert result["area_certainty"].lower() == "approximate"
        # Integral of 3*(1-x*x/16) from -4 to 4, plus the lower semicircle.
        expected = 16 + (8 * math.pi if case == "arc" else 0)
        suffix = "_cad" if command == "audit" else ""
        assert result["total_net_area" + suffix] == pytest.approx(expected, abs=1e-9 if case == "split" else 0.01)


@pytest.mark.parametrize("kind", ["lines", "spline", "arc"])
@pytest.mark.parametrize("reverse", [False, True])
def test_crossing_chord_polygonizer(tmp_path, kind, reverse):
    from shapely.geometry import Polygon, box

    doc = ezdxf.new("R2010", units=4)
    space = doc.modelspace()
    if kind == "lines":
        ring(space, [(-4, 0), (4, 0), (4, 4), (-4, 4)])
        first = box(-4, 0, 4, 4)
    else:
        space.add_line((-4, 0), (4, 0))
        if kind == "arc":
            space.add_arc((0, 0), 4, 0, 180)
            first = Polygon([(4*math.cos(i*math.pi/4096), 4*math.sin(i*math.pi/4096))
                             for i in range(4097)])
        else:
            controls = [(-4, 0, 0), (0, 6, 0), (4, 0, 0)]
            space.add_open_spline(controls[::-1] if reverse else controls, degree=2)
            first = Polygon([(i/512, 3*(1-(i/2048)**2)) for i in range(-2048, 2049)])
    pts = [(-1.13, 1), (1.27, 1), (1.27, 5), (-1.13, 5)]
    ring(space, pts[::-1] if reverse else pts)
    second = Polygon(pts)
    expected = sorted([first.difference(second).area, second.difference(first).area,
                       first.intersection(second).area])
    path = tmp_path / "crossings.dxf"
    doc.saveas(path)
    for command in ("measure", "loops", "audit"):
        trace = tmp_path / f"{command}.jsonl"
        current = invoke(path, "--no-rotate", "--layout", "Model", command=command,
                         CADPEEK_TRACE_JSONL=str(trace))
        legacy = invoke(path, "--no-rotate", "--layout", "Model", command=command,
                        CADPEEK_POLYGONIZER="legacy")
        assert current == legacy
        with trace.open() as records:
            events = [e["data"] for e in map(json.loads, records) if e["node"] == "topo.polygonizer"]
        assert events and all(e["used"] == "geo-polygonize-core" and e["faces"] == 3
                              for e in events), events
        assert all((e["spline_chords"] > 0) == (kind == "spline") for e in events)
        assert all((e["modified_arcs"] > 0) == (kind == "arc") for e in events)
        if command == "loops":
            assert sorted(f["area"] for f in current["loops"]) == pytest.approx(expected, abs=0.01)
        suffix = "_cad" if command == "audit" else ""
        assert current["total_net_area" + suffix] == pytest.approx(first.union(second).area, abs=0.01)


@pytest.mark.parametrize("nested", [False, True])
def test_polygonizer_batch_preserves_whole_components(tmp_path, nested):
    doc = ezdxf.new("R2010", units=4)
    space = doc.modelspace()

    def rectangle(x, y, w, h):
        # Leave the last side to a separate entity so this enters open-edge stitching.
        points = [(x + w * i / 1024, y) for i in range(1025)]
        points.extend((x + w * i / 1024, y + h) for i in range(1024, -1, -1))
        space.add_lwpolyline(points)
        space.add_line(points[-1], points[0])

    rectangle(0, 0, 32, 16)
    if nested:
        rectangle(8, 4, 16, 8)
        space.add_line((0, 4), (8, 4))
    else:
        rectangle(48, 0, 16, 8)
        space.add_line((32, 0), (48, 0))
    path = tmp_path / "batch.dxf"
    doc.saveas(path)
    for command in ("loops", "measure", "audit"):
        trace = tmp_path / f"{command}.jsonl"
        result = invoke(path, "--layout", "Model", "--no-rotate", command=command,
                        CADPEEK_TRACE_JSONL=str(trace))
        legacy = invoke(path, "--layout", "Model", "--no-rotate", command=command,
                        CADPEEK_POLYGONIZER="legacy")
        assert result == legacy
        suffix = "_cad" if command == "audit" else ""
        assert result["total_net_area" + suffix] == pytest.approx(384 if nested else 640)
        assert result["total_gross_area" + suffix] == pytest.approx(512 if nested else 640)
        if command == "loops":
            assert sorted(f["area"] for f in result["loops"]) == pytest.approx([128, 512])
        events = [json.loads(line) for line in trace.read_text().splitlines()]
        batches = [e["data"] for e in events if e["node"] == "topo.polygonizer_batches"]
        decisions = [e["data"] for e in events if e["node"] == "topo.polygonizer"]
        assert decisions
        runs = [e["data"] for e in events if e["node"] == "topo.polygonizer_runs"]
        if nested:
            assert runs and all(e["edges"] > 4096 and e["lines"] == 8 for e in runs)
        else:
            assert not runs
            assert batches and all(e["batch_edges"] == [2050, 2050] for e in batches)
        assert all(e["used"] == "geo-polygonize-core" and e["faces"] == 2 for e in decisions)
        if command == "loops":
            assert sum(row["measurement"]["source_records"] for row in result["loops"]) >= 4100


@pytest.mark.parametrize("reverse", [False, True])
def test_polygonizer_restores_directed_runs_with_divider(tmp_path, reverse):
    doc = ezdxf.new("R2010", units=4)
    space = doc.modelspace()
    for layer in ("frame", "divider", "shared"):
        doc.layers.add(layer)
    # The divider meets degree-three nodes halfway along the two long runs.
    points = [(i / 32, 0) for i in range(2049)]
    points.extend((i / 32, 16) for i in range(2048, -1, -1))
    if reverse:
        points.reverse()
    space.add_lwpolyline(points, dxfattribs={"layer": "frame"})
    space.add_line(points[-1], points[0], dxfattribs={"layer": "frame"})
    space.add_line((32, 0), (32, 16), dxfattribs={"layer": "divider"})
    space.add_line((.03125, 0), (0, 0), dxfattribs={"layer": "shared"})
    path = tmp_path / "divider.dxf"
    doc.saveas(path)
    trace = tmp_path / "divider.jsonl"
    args = ["--layout", "Model", "--no-rotate"]
    result = invoke(path, *args, command="loops", CADPEEK_TRACE_JSONL=str(trace))
    assert result == invoke(path, *args, command="loops", CADPEEK_POLYGONIZER="legacy")
    assert result["total_net_area"] == 1024
    assert [r["area"] for r in result["loops"]] == [512, 512]
    assert sorted(r["measurement"]["source_records"] for r in result["loops"]) == [2050, 2051]
    assert all(len(r["vertices"]) == 2050 for r in result["loops"])
    assert sorted(r["source_layers"] for r in result["loops"]) == [
        ["divider", "frame"], ["divider", "frame", "shared"]]
    events = [json.loads(line) for line in trace.read_text().splitlines()]
    runs = [e["data"] for e in events if e["node"] == "topo.polygonizer_runs"]
    assert runs == [{"edges": 4099, "lines": 7}]
    assert any(e["node"] == "topo.polygonizer" and e["data"]["used"] == "geo-polygonize-core"
               and e["data"]["faces"] == 2 for e in events)


def test_polygonizer_never_flattens_over_budget_bends(tmp_path):
    doc = ezdxf.new("R2010", units=4)
    space = doc.modelspace()
    points = [(i, (i % 2) * .01) for i in range(4101)]
    points.extend([(4100, 4), (0, 4)])
    space.add_lwpolyline(points)
    space.add_line(points[-1], points[0])
    path = tmp_path / "bends.dxf"
    doc.saveas(path)
    trace = tmp_path / "bends.jsonl"
    args = ["--layout", "Model", "--no-rotate"]
    result = invoke(path, *args, command="loops", CADPEEK_TRACE_JSONL=str(trace))
    assert result == invoke(path, *args, command="loops", CADPEEK_POLYGONIZER="legacy")
    assert result["total_net_area"] == pytest.approx(4100 * 3.995)
    events = [json.loads(line) for line in trace.read_text().splitlines()]
    decisions = [e["data"] for e in events if e["node"] == "topo.polygonizer"]
    assert decisions and all(e["used"] == "legacy" and e["reason"] == "graph_limit" for e in decisions)
    assert not any(e["node"] == "topo.polygonizer_runs" for e in events)


def test_line_partition_known_rectangles(tmp_path):
    from collections import Counter

    from shapely.geometry import Polygon

    doc = ezdxf.new("R2010", units=4)
    space = doc.modelspace()
    path = tmp_path / "strips.dxf"
    expected = Counter()
    for i in range(48):
        x = (100_000_000 if i % 2 else 0) + 100*i
        z = (i % 3 - 1) * 12
        h = 4 + i % 9
        widths = [2 + (j * 3 + i) % 7 for j in range(1 + i % 8)]
        right = x + sum(widths)
        outline = [(x, 0, z), (right, 0, z), (right, h, z), (x, h, z)]
        ring(space, outline if i % 4 < 2 else outline[::-1])
        for width in widths:
            end = x + width
            expected[((x, 0, end, h), width*h, 2*(width+h))] += 1
            if end < right:
                a, b = (end, 0, z), (end, h, z)
                space.add_line(a, b)
                if i % 3 == 0:
                    space.add_line(b, a)
            x = end
    doc.saveas(path)
    trace = tmp_path / "strips.jsonl"
    result = invoke(path, "--limit", "0", "--no-rotate", command="loops",
                    CADPEEK_TRACE_JSONL=str(trace))
    assert not result["truncated"] and not result["loops_incomplete"]
    assert result["total_net_area"] == sum(k[1] * n for k, n in expected.items())
    for loop in result["loops"]:
        poly = Polygon(loop["vertices"])
        assert poly.is_valid and poly.exterior.is_ccw
        assert poly.area == loop["area"] and poly.length == loop["perimeter"]
        x, y, u, v = poly.bounds
        assert set(map(tuple, loop["vertices"])) == {(x, y), (x, v), (u, v), (u, y)}
        expected[(poly.bounds, poly.area, poly.length)] -= 1
    assert not any(expected.values())
    with trace.open() as records:
        events = [e["data"] for e in map(json.loads, records) if e["node"] == "topo.polygonizer"]
    assert len(events) == 48 and all(e["used"] == "geo-polygonize-core" for e in events)
    assert sum(e["faces"] for e in events) == 216
    assert {e["z"] for e in events} == {-12, 0, 12}


def test_faces_are_independent_and_paged(tmp_path):
    doc = ezdxf.new()
    space = doc.modelspace()
    path = tmp_path / "grid.dxf"
    handles = ring(space, [(0, 0), (8, 0), (8, 4), (0, 4)])
    reverse = space.add_line((8, 0), (0, 0)).dxf.handle
    divider = space.add_line((2, -1), (2, 5)).dxf.handle
    space.add_circle((3, 2), 1)
    doc.saveas(path)
    for args in [[], ["--loops"], ["--loops", "--min-area", "100"]]:
        raw = invoke(path, *args)
        with_faces = invoke(path, *args, "--line-faces")
        report = with_faces.pop("line_faces")
        assert raw == with_faces
        assert report["area_sum"] == 32 and report["stable_total"] == 2
    assert sorted(f["area"] for f in report["faces"]) == [8, 24]
    for i, f in enumerate(report["faces"]):
        page = invoke(path, "--loops", "--line-faces", "--limit", "1",
                      "--offset", str(i))["line_faces"]
        assert page["faces"] == [f] and page["returned"] == 1
        assert page["next_offset"] == (1 if i == 0 else None)
        spans = {s["handle"]: s["interval"] for s in f["sources"]}
        assert divider in spans
        assert spans[reverse] == pytest.approx([1-t for t in spans[handles[0]]])
    summary = invoke(path, "--line-faces", command="audit")["line_faces"]
    assert summary == invoke(path, "--line-faces")["line_faces"]
    assert "faces" not in summary and summary["complete"]
    page = invoke(path, "--line-faces", "--loops", "--no-vertices", "--limit", "0")["line_faces"]
    assert all("vertices" not in row for row in page["faces"])
    assert invoke(path, "--line-faces", "--bbox", "0,0,2,4")["line_faces"]["area_sum"] == 8
    assert invoke(path, "--line-faces", "--bbox", "1,1,3,3")["line_faces"]["total"] == 0
    failed = invoke(path, "--line-faces", CADPEEK_NODING_BUDGET_MS="0")["line_faces"]
    assert not failed["complete"] and failed["area_sum"] is None
    assert failed["reasons"] and failed["stable_area_sum"] is None


def test_no_implicit_gap_closure_and_no_hole_deduction(tmp_path):
    doc = ezdxf.new()
    doc.layers.add("gap")
    doc.layers.add("inner")
    space = doc.modelspace()
    path = tmp_path / "holes.dxf"
    ring(space, [(0, 0), (10, 0), (10, 10), (0, 10)])
    ring(space, [(2, 2), (4, 2), (4, 4), (2, 4)], "inner")
    pts = [(20, 0), (30, 0), (30, 10), (20, 10), (20, 1e-6)]
    for a, b in pairwise(pts):
        space.add_line(a, b, dxfattribs={"layer": "gap"})
    doc.saveas(path)
    value = invoke(path, "--line-faces", "--gap-tol", "0.01")
    assert value["line_faces"]["area_sum"] == 104
    assert value["line_faces"]["total"] == 2
    assert invoke(path, "--line-faces", "--layer", "gap")["line_faces"]["total"] == 0
    assert invoke(path, "--line-faces", "--layer", "inner")["line_faces"]["area_sum"] == 4


def test_resolution_warning_keeps_raw_edges(tmp_path):
    doc = ezdxf.new()
    space = doc.modelspace()
    path = tmp_path / "precision.dxf"
    # At 3e-13 the apex clears the split tolerance but the width stays below it.
    ring(space, [(0, 0), (2, 0), (1, 3e-13)])
    ring(space, [(3, 0), (3 + 1e-6, 0), (3, 1e-7)])
    doc.saveas(path)
    report = invoke(path, "--line-faces", "--loops")["line_faces"]
    assert report["stable_total"] == report["review_count"] == 1
    assert report["total"] == 2 and report["area_sum"] > report["stable_area_sum"]
    assert [f["area"] for f in report["faces"] if not f["needs_review"]] == pytest.approx([5e-14], abs=1e-22)
    assert all(len(f["sources"]) == 3 for f in report["faces"])
    # Below the endpoint tolerance the apex is already on the base at noding.
    doc = ezdxf.new()
    ring(doc.modelspace(), [(0, 0), (2, 0), (1, 1e-13)])
    doc.saveas(path)
    assert invoke(path, "--line-faces")["line_faces"]["total"] == 0


def test_insert_paths_are_distinct(tmp_path):
    doc = ezdxf.new()
    path = tmp_path / "instances.dxf"
    block = doc.blocks.new("UNIT")
    ring(block, [(0, 0), (1, 0), (0, 1)])
    refs = [doc.modelspace().add_blockref("UNIT", (i, 0)).dxf.handle for i in (2, 4)]
    doc.saveas(path)
    report = invoke(path, "--line-faces", "--loops")["line_faces"]
    assert report["area_sum"] == 1
    paths = {tuple(s["insert_handle_path"]) for f in report["faces"] for s in f["sources"]}
    assert paths == {(h,) for h in refs}
