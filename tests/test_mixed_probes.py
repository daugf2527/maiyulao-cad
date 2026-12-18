"""Regression cases for the mixed curve evaluation tools."""

import json
import math
import os
import subprocess
from collections import Counter

import pytest

ezdxf = pytest.importorskip("ezdxf")
pytest.importorskip("networkx")
pytest.importorskip("shapely", minversion="2")
import shapely as geo
from mixed_branch_probe import inspect_branches
from mixed_depth_probe import depth
from mixed_native_depth import check_plane, z_gap
from mixed_partition_probe import directed_boundaries, intervals, noded, trace_origins
from shapely import LineString


def test_native_arc_crossing_zero_and_identity_guards():
    import math

    arc = dict(document=0, path=["A"], spatial=dict(placement=None, geometry=dict(
        kind="circular", center=[0, 0, 0], normal=[0, 0, 1], radius=1,
        angles=[7 * math.pi / 4, math.pi / 4])))
    line = dict(document=0, path=["A"], spatial=dict(placement=None, geometry=dict(
        kind="line", ends=[[-2, 0, 0], [2, 0, 0]])))
    result = check_plane(arc, line, 1e-10)
    assert result["state"] == "candidate"
    assert len(result["candidates"]) == 1
    assert result["candidates"][0] == pytest.approx((1., 0.))
    assert check_plane(arc, dict(line, path=["B"]), 1e-10)["state"] == "different_instance"
    assert check_plane(arc, dict(line, spatial=None), 1e-10)["state"] == "missing_geometry"
    line["spatial"]["geometry"]["ends"] = [[-2, 0, 0], [-0.5, 0, 0]]
    assert check_plane(arc, line, 1e-10)["state"] == "separated"
    line["spatial"]["geometry"]["ends"][1][2] = 1
    assert check_plane(arc, line, 1e-10)["state"] == "off_plane_or_collapsed"
    arc["spatial"]["placement"] = line["spatial"]["placement"] = [0] * 16
    assert check_plane(arc, line, 1e-10)["state"] == "nonrigid"
    assert z_gap(None, [0, 1]) is None
    assert z_gap([1, 3], [3, 4]) == 0
    assert z_gap([5, 7], [1, 3]) == 2
    with pytest.raises(ValueError, match="invalid height"):
        z_gap([1, 0], [1, 2])


@pytest.mark.parametrize("reverse", [True, False])
def test_native_endpoint_identity_and_interior_hit(reverse):
    import math
    arc = dict(document=0, path=["A"], spatial=dict(placement=None, geometry=dict(
        kind="circular", center=[0, 0, 0], normal=[0, 0, 1], radius=1,
        angles=[0, math.pi / 2])))
    ends = [[1, 0, 0], [2, 0, 0]]
    line = dict(document=0, path=["A"], spatial=dict(placement=None, geometry=dict(
        kind="line", ends=ends[::-1] if reverse else ends)))
    record = check_plane(arc, line, 1e-9, endpoints=True)
    assert record["endpoints"] == [dict(line_end=int(reverse), conic_end=0, gap=0)]
    assert record["circle_hits"] == 1 and record["untrimmed_hits"] == 2
    assert "endpoints" not in check_plane(arc, line, 1e-9)
    line["spatial"]["geometry"]["ends"] = [[0, 0, 0], [2, 0, 0]]
    assert check_plane(arc, line, 1e-9, endpoints=True)["endpoints"] == []


def test_finite_arc_join_distinguishes_near_tangent_from_exact_contact():
    import math

    arc = dict(document=0, path=[], spatial=dict(placement=None, geometry=dict(
        kind="circular", center=[0, 0, 0], normal=[0, 0, 1], radius=67,
        angles=[1.5 * math.pi, 0.])))
    line = dict(document=0, path=[], spatial=dict(placement=None, geometry=dict(
        kind="line", ends=[[67 + 2e-9, 0, 0], [67 + 2e-9, 10, 0]])))
    result = check_plane(arc, line, 1e-7, endpoints=True, vertex_tol=1e-10)
    wide, narrow = result["finite_checks"]
    assert len(wide["candidates"]) == 1
    assert wide["candidates"][0]["within_tolerance"]
    assert not any(hit["within_tolerance"] for hit in narrow["candidates"])
    assert wide["candidates"][0]["radial_error"] > narrow["tolerance"]
    assert all(hit["radial_error"] > narrow["tolerance"] for hit in narrow["candidates"])
    line["spatial"]["geometry"]["ends"] = [[67, 0, 0], [67, 10, 0]]
    exact = check_plane(arc, line, 1e-7, vertex_tol=1e-10)
    for test in exact["finite_checks"]:
        hit, = test["candidates"]
        assert hit["line_gap"] == hit["radial_error"] == 0
        assert hit["within_tolerance"]
    assert "finite_checks" not in check_plane(arc, line, 1e-7)
    with pytest.raises(ValueError, match="invalid vertex tolerance"):
        check_plane(arc, line, 1e-7, vertex_tol=1e-5)


def test_depth_keeps_xy_overlap_separate_from_spatial_contact():
    a = {"type": "LINE", "world": [[0, 0, 0], [0, 1, 0]]}
    b = {"type": "LINE", "world": [[0, 0, 2], [0, 1, 2]]}
    assert depth(a, b, 1e-10)["status"] == "separated"
    assert depth(a, a, 1e-10)["status"] == "near_endpoint"
    b["world"] = [[0, 0, 1], [0, 1, -1]]
    assert depth(a, b, 1e-10)["status"] == "review"
    b.update(
        type="ARC",
        params=[0.0, 3.14],
        radius=1.0,
        axes=[[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        world=[[0, 0, 0.01], [0, 1, 0.01]],
    )
    assert depth(a, b, 1e-10)["status"] == "review"


def test_event_ledger_preserves_coincident_sources_and_rejects_nearby_chord():
    lines = [
        [(0, 0), (4, 0)],
        [(4, 0), (0, 0)],
        [(0, 1e-12), (4, 1e-12)],
        [(2, -1), (2, 1)],
    ]
    raw = geo.linestrings(lines)
    sources = {
        i: {"handle": str(i), "path": [], "document": 0, "type": "LINE"}
        for i in range(4)
    }
    ledger = trace_origins(
        [((0.0, 0.0), (2.0, 0.0))],
        {0: {0, 1, 2}},
        [(i, 0, p) for i, p in enumerate(lines)],
        raw,
        geo.STRtree(raw),
        sources,
    )
    assert ledger[0]["event_rows"] == [0, 1]
    assert ledger[0]["candidates"][2]["events"] == [False, False]


def test_folded_span_checks_both_branches():
    line = LineString([(0, 0), (1, 0)])
    parts = [
        {"local": [0, 0.25], "ends": [[0, 0], [-1, 0]], "geo": "point"},
        {"local": [0.25, 1], "ends": [[-1, 0], [1, 0]], "geo": "overlap"},
    ]
    assert inspect_branches(line, {"branches": parts}) == "backtrack"
    with pytest.raises(ValueError, match="missing interval"):
        inspect_branches(line, {"branches": parts[:1]})
    parts[0]["geo"] = "overlap"
    with pytest.raises(ValueError, match="branch disagreement"):
        inspect_branches(line, {"branches": parts})


def test_branch_extrema_from_cubic(tmp_path):
    binary = os.environ.get("CAD_MIXED_COMPARE")
    if not binary:
        pytest.skip("set CAD_MIXED_COMPARE")
    doc = ezdxf.new()
    net = [[0, 0], [-1, 0], [1, 0], [2, 0]]
    doc.modelspace().add_open_spline(net, knots=[0.0] * 4 + [1.0] * 4)
    path = tmp_path / "folded.dxf"
    doc.saveas(path)
    request = {
        "row": 0,
        "span": 3,
        "offset": [0, 0],
        "net": net,
        "eps": 1e-12,
        "ends": [[0, 0], [1, 0]],
    }
    reply = json.loads(
        subprocess.check_output(
            [binary, path, "--branches"], input=json.dumps(request).encode(), timeout=20
        )
    )
    assert inspect_branches(LineString(request["ends"]), reply) == "backtrack"
    assert [part["geo"] for part in reply["branches"]] == ["point", "overlap"]


@pytest.mark.parametrize("count", [3, 4])
def test_generated_domains_are_not_raw_knots(tmp_path, count):
    binary = os.environ.get("CAD_MIXED_COMPARE")
    if not binary:
        pytest.skip("set CAD_MIXED_COMPARE")
    doc = ezdxf.new()
    m = doc.modelspace()
    m.add_spline([(0, 0), (1, 1), (2, 0), (3, 1)][:count])
    m.add_line((0, -1), (2, 1))
    path = tmp_path / "fit.dxf"
    doc.saveas(path)
    result = subprocess.run(
        [binary, path], check=False, capture_output=True, timeout=20
    )
    out = json.loads(result.stdout)
    if count == 4:
        assert result.returncode == 2 and out["reason"] == "generated_spline_parameters"
    else:
        assert result.returncode == 0
        assert out["entities"][0]["spline_basis"] == "fit_chord"
        (hit,) = out["hits"]
        assert hit["spans"] == [1, 0]
        assert hit["parameters"][0] > 1 and hit["residual"] < 1e-12


@pytest.mark.parametrize(
    ("net", "valid"),
    [
        ([[0, 0], [0.5, 0], [1, 0]], True),
        ([[0, 0], [1.5, 0], [1, 0]], False),
        ([[0, 0], [0.5, 1e-13], [1, 0]], False),
        ([[0, 1e-13], [0.5, 1e-13], [1, 1e-13]], False),
    ],
)
def test_interval_probe_rejects_bad_chord(net, valid):
    probe = {
        "line": [0, 0],
        "other": [1, 3],
        "ends": [[0, 0], [1, 0]],
        "net": net,
        "geo": "overlap",
        "checks": [{"within": True, "point": [x, 0]} for x in (0, 1)],
    }
    report = {
        "uncertain": [[3, 7, "collinear_curve"]],
        "interval_probes": [{"rows": [3, 7], "probe": probe}],
        "eps": 1e-10,
    }
    sources = {3: {"type": "LINE"}, 7: {"type": "SPLINE"}}
    (item,) = intervals(report, sources)
    assert item["verified"] is valid
    report["interval_probes"].clear()
    with pytest.raises(ValueError, match="missing interval"):
        list(intervals(report, sources))


def test_articulation_preserves_shells_and_duplicate_owners():
    lines = [
        [(0, 0), (1, 0), (1, 1), (0, 1), (0, 0)],
        [(1, 1), (2, 1), (2, 2), (1, 2), (1, 1)],
        [(1, 0), (0, 0)],
        [(3, 0), (4, 0)],
    ]
    g = noded({i: {"points": line} for i, line in enumerate(lines)}, directed=True)
    assert g["whole"] == g["split"] == g["blocks"] == 2
    assert g["aliases"] == 1 and g["unrepresented"] == []
    assert g["lost"] == g["extra"] == g["unassigned"] == 0
    d = g["directed"]
    assert d["whole"] == d["split"] == 8
    assert d["contributions"] == d["split_contributions"] == 9
    assert d["lost"] == d["extra"] == d["unknown"] == d["split_unknown"] == 0


def test_geos_tagged_chains_reject_gaps_and_preserve_repeats(monkeypatch):
    from edge_lineage import tagged_chords

    def check(output):
        monkeypatch.setattr(subprocess, "run", lambda *a, **kw: subprocess.CompletedProcess(
            a, 0, stdout=output))
        return tagged_chords([[(0, 0), (1, 0)]], "unused")

    with pytest.raises(ValueError, match="bad source"):
        check("1 0 0 1 0")
    with pytest.raises(ValueError, match="discontinuous"):
        check("0 0 0 .5 0\n0 .6 0 1 0")
    with pytest.raises(ValueError, match="truncated"):
        check("0 0 0 .5 0")
    with pytest.raises(ValueError, match="empty"):
        check("0 0 0 0 0")
    tags = check("0 0 0 1 0\n0 1 0 0 0\n0 0 0 1 0")
    assert tags[((0, 0), (1, 0))] == [(0, True), (0, False), (0, True)]


def test_grid_walks_check_inventory_and_directions():
    from edge_lineage import grid_walks, tagged_chords

    binary = os.environ.get("CAD_GEOS_LINEAGE")
    if not binary:
        pytest.skip("set CAD_GEOS_LINEAGE")
    coords = [[(0, 0), (3, 2)], [(3, 2), (0, 0)], [(0, 2), (3, 0)]]
    tags = tagged_chords(coords, binary, grid=1)
    assert tags[((0, 0), (2, 1))] == [(0, True), (1, False)]
    assert len(tags) == 4
    ring = geo.Polygon([(0, 0), (3, 2), (0, 2), (0, 0)])
    paths = [LineString(c) for c in coords[:2] + [[(3, 2), (0, 2), (0, 0)]]]
    inputs = list(enumerate(paths, 4))
    noded = geo.union_all(paths, grid_size=1)
    report = grid_walks(binary, 1, inputs, noded, [ring], {0})
    assert report["walks"][0] == [[(4, 0, True), (5, 0, False)], [(6, 0, True)], [(6, 1, True)]]
    with pytest.raises(ValueError, match="inventory"):
        grid_walks(binary, 1, inputs, paths[0], [ring], {0})
    with pytest.raises(ValueError, match="unlabelled"):
        grid_walks(binary, 1, inputs, noded, [geo.box(0, 0, 1, 1)], {0})
    with pytest.raises(ValueError, match="missing open"):
        grid_walks(binary, 1, [], noded, [ring], {0})
    for grid in ("0", "-1", "inf", "nan", "1x", "1e-320"):
        with pytest.raises(subprocess.CalledProcessError) as exc:
            tagged_chords(coords, binary, grid=grid)
        assert exc.value.returncode == 2


def test_pregrid_walk_requires_exact_whole_chords_and_closed_joins():
    from edge_lineage import pregrid_walks

    a, b, c = (0, 0), (3, 0), (0, 3)
    ring = geo.Polygon([a, b, c, a])
    walk = [[(0, 0, True), (1, 0, False)], [(2, 0, True)], [(2, 1, True)]]

    def lift(first=(a, b), second=(b, a), last=(b, c, a)):
        raw = list(map(LineString, (first, second, last)))
        inputs = list(enumerate(geo.set_precision(raw, 1)))
        return pregrid_walks(1, inputs, raw, [ring], {0: walk})[0]

    assert lift().equals_exact(ring, 0)
    assert lift(first=(a, (0.1, 0), b)) == "vertex_change"
    assert lift(first=(a, (4, 0))) == "split_chord"
    assert lift(second=(b, (0.1, 0))) == "ambiguous_endpoints"
    assert lift(last=((3.1, 0), c, a)) == "open_join"
    assert lift(last=(b, c, (0, 0.1))) == "open_join"


def test_cycle_keeps_source_direction_and_multiplicity():
    from edge_lineage import _cycle

    ring = geo.Polygon([(0, 0), (0, 1), (1, 0), (0, 0)])
    a, b, c = [(3, 1, False)] * 2, [(4, 2, True)], [(3, 2, True)]
    cycle = _cycle([a, b, c], ring)
    assert cycle == _cycle([b, c, a], ring)
    assert cycle == _cycle([[(3, 2, False)], [(4, 2, False)], [(3, 1, True)] * 2],
                           geo.reverse(ring))
    assert cycle != _cycle([a[:1], b, c], ring)
    assert cycle != _cycle([a, [(4, 2, False)], c], ring)
    assert cycle != _cycle([a, c, b], ring)


def test_floating_faces_match_split_sources_and_reject_changed_inputs():
    from edge_lineage import floating_faces, grid_walks

    binary = os.environ.get("CAD_GEOS_LINEAGE")
    if not binary:
        pytest.skip("set CAD_GEOS_LINEAGE")
    raw = [LineString(coords) for coords in [
        [(0, 0), (4, 0), (4, 2)], [(4, 2), (0, 2), (0, 0)],
        [(2.1, -1), (2.1, 3)], [(4, 0), (0, 0)]]]
    lines = geo.set_precision(raw, 1)
    inputs = list(enumerate(lines))
    noded = geo.union_all(lines, grid_size=1)
    rings = geo.get_parts(geo.polygonize(geo.get_parts(noded)))
    walks = grid_walks(binary, 1, inputs, noded, rings, {0, 1})["walks"]
    report, matched = floating_faces(binary, 1, inputs, raw, rings, walks)
    assert report["faces"] == 2 and sorted(report["cycles"].values()) == [0, 1]
    assert sorted(p.area for p in matched.values()) == pytest.approx([3.8, 4.2])
    with pytest.raises(ValueError, match="membership changed"):
        floating_faces(binary, 1, inputs[:-1], raw, rings, walks)
    raw[2] = LineString([(2.1, -1), (2.1, -0.9), (2.1, 3)])
    report, matched = floating_faces(binary, 1, inputs, raw, rings, walks)
    assert not matched and set(report["cycles"].values()) == {"vertex_change"}


def test_geos_lineage_preserves_reverse_aliases_and_reassembled_holes():
    binary = os.environ.get("CAD_GEOS_LINEAGE")
    if not binary:
        pytest.skip("set CAD_GEOS_LINEAGE")
    paths = [
        [(0, 0), (4, 0), (4, 4), (0, 4), (0, 0)],
        [(1, 1), (2, 1), (2, 2), (1, 2), (1, 1)],
        [(4, 0), (0, 0)],
        [(2, 1), (1, 1)],
        [(1, 1), (2, 1)],
    ]
    sources = {i: dict(points=pts, document=0, handle="A", path=[str(i)], type="POLYLINE")
               for i, pts in enumerate(paths)}
    report = noded(sources, lineage=binary)["lineage"]
    assert report["edges"] == 8
    assert report["fragments"] == report["chords"] == 11
    assert report["exterior"]["contributions"] == 11
    assert report["interior"]["contributions"] == 6
    for k in ("exterior", "interior"):
        assert report[k]["lost"] == report[k]["extra"] == 0
        assert not report[k]["changes"]


def test_window_native_contacts_preserve_review_and_require_complete_results():
    from io import StringIO
    from mixed_window_replay import check_pairs

    report = dict(inputs=[dict(row=i) for i in range(33)], pairs=3,
                  candidate_pairs=[[0, 1], [1, 32], [2, 32]],
                  contacts=[[0, 1, 1]], uncertain=[[1, 32, "near_tangent"]])
    lines = [json.dumps(dict(rows=pair, hits=hits)) + "\n"
             for pair, hits in zip(report["candidate_pairs"], [[{}], {"reason": "near_tangent"}, []])]
    assert check_pairs(report, StringIO("".join(lines))) == dict(
        contact=1, hits=1, unresolved=1, rejected=1, cross_unresolved=1, cross_rejected=1)
    with pytest.raises(ValueError, match="missing pair"):
        check_pairs(report, StringIO("".join(lines[:2])))
    with pytest.raises(ValueError, match="changed contact"):
        check_pairs(report, StringIO("".join(lines).replace("near_tangent", "solver")))


def test_window_noding_keeps_crossings_holes_and_reverse_occurrences():
    from itertools import pairwise
    from mixed_window_replay import check_windows

    binary = os.environ.get("CAD_GEOS_LINEAGE")
    if not binary:
        pytest.skip("set CAD_GEOS_LINEAGE")
    coords = list(pairwise([(0, 0), (6, 0), (6, 6), (0, 6), (0, 0)]))
    coords += list(pairwise([(1, 1), (2, 1), (2, 2), (1, 2), (1, 1)]))
    coords.extend([((6, 0), (0, 0)), ((4, -1), (4, 7))])
    report = check_windows(coords, binary, batch=1, limit=6)
    assert report["windows"] == 10 and report["max_inputs"] <= 6
    assert report["cross_pairs"] > 0
    assert report["faces"] == 3 and report["holes"] == 1
    assert report["edges"] == 13 and report["fragments"] == 15
    with pytest.raises(ValueError, match="neighborhood budget"):
        check_windows(coords, binary, batch=2, limit=2)


def test_lineage_does_not_fabricate_parameters_or_lose_direction(monkeypatch):
    import edge_lineage

    a, b = (30607.0538900811, 0.), (30607.053890081104, 0.)
    line = [(5388.981912676478, 0.), (57032.68431899184, 0.)]
    raw = geo.linestrings([line])
    src = {9: dict(document=1, handle="AA", type="LINE", path=["BB"])}
    monkeypatch.setattr(edge_lineage, "tagged_chords", lambda *_: {(a, b): [(0, True)]})
    whole = Counter({(b, a): 2})
    side = edge_lineage.audit_tags(
        None, [(9, 0, line)], raw, [(a, b)], src, {0: []},
        {"exterior": (whole, Counter({(b, a): 1}))},
    )["exterior"]
    assert side["recovered"] == side["added"] == 2
    assert side["lost"] == 1 and side["extra"] == side["forward"] == 0
    item, = side["changes"][0]["added"]
    assert item["path"] == ["BB"] and not item["forward"]
    assert item["parameters"][0] == item["parameters"][1]
    with pytest.raises(ValueError, match="inventory mismatch"):
        edge_lineage.audit_tags(None, [(9, 0, line)], raw, [tuple(line)], src, {}, {})


def test_independent_noding_detects_cross_component_intersection():
    from edge_lineage import independent_tags, tagged_chords

    binary = os.environ.get("CAD_GEOS_LINEAGE")
    if not binary:
        pytest.skip("set CAD_GEOS_LINEAGE")
    coords = [[(1, 0), (-1, 0)], [(0, -1), (0, 1)]]
    original = [(9, 1, coords[0]), (6, 2, coords[1])]
    tags = tagged_chords(coords, binary)

    def audit(*groups):
        return independent_tags(binary, original, tags, [dict(rows=r) for r in groups])

    assert not audit([6, 9])["changes"]
    separated = audit([9], [6])
    assert separated["lost"] == 4 and separated["extra"] == 2
    assert sorted((v["row"], v["chord"], v["forward"]) for t in separated["changes"]
                  for v in t["extra"]) == [(6, 2, True), (9, 1, False)]
    with pytest.raises(ValueError, match="overlapping"):
        audit([6, 9], [9])


def test_envelopes_keep_possible_contacts_without_asserting_intersection():
    from edge_lineage import envelope_groups

    sources = {1: dict(points=[(0, 0), (2, 2)]), 2: dict(points=[(0, 1), (2, 3)]),
               3: dict(points=[(2, 3), (4, 3)]), 4: dict(points=[(6, 6), (7, 7)])}
    parts = [dict(rows=[i]) for i in sources]
    assert envelope_groups(sources, parts) == [dict(rows=[1, 2, 3]), dict(rows=[4])]
    with pytest.raises(ValueError, match="membership"):
        envelope_groups(sources, parts[:-1])


def test_detached_holes_require_parent_reassembly():
    def square(lo, hi):
        return [(lo, lo), (hi, lo), (hi, hi), (lo, hi), (lo, lo)]

    paths = [square(0, 10), square(1, 8), square(2, 7), [(8, 1), (1, 1)], [(20, 0), (21, 0)]]
    sources = {i: dict(points=pts, document=0, handle=str(i), path=[], type="POLYLINE")
               for i, pts in enumerate(paths)}
    report = noded(sources, audit_rings=True)
    h = report["holes"]
    assert h["holes"] == h["split"]["lost"] == h["joined"]["holes"] == 2
    assert h["retained"] == 12 and report["edges"] == 13
    assert h["joined"]["lost"] == h["joined"]["extra"] == h["invalid"] == 0
    assert h["exterior_lost"] == h["exterior_extra"] == 0
    assert h["split"]["directed"]["edge_lost"] == 8
    joined = h["joined"]["directed"]
    assert joined["whole"] == joined["split"] == 8
    assert joined["contributions"] == joined["split_contributions"] == 9
    assert sum(e["count"] for e in report["hole_intervals"]) == 9
    assert joined["lost"] == joined["extra"] == joined["unknown"] == 0
    assert not report["interior_unknown"] and not report["exterior_unknown"]


def test_open_chains_cannot_become_holes_after_reassembly():
    report = noded({1: {"points": [(0, 0), (1, 0), (1, 1)]}}, audit_rings=True)
    assert report["holes"]["retained"] == report["holes"]["joined"]["holes"] == 0


def test_interval_replay_direction_and_validation(tmp_path):
    binary = os.environ.get("CAD_MIXED_COMPARE")
    if not binary:
        pytest.skip("set CAD_MIXED_COMPARE")
    doc = ezdxf.new()
    doc.modelspace().add_line((0, 0), (3, 0))
    doc.modelspace().add_arc((0, 0), 3, 0, 90)
    path = tmp_path / "intervals.dxf"
    doc.saveas(path)
    def replay(items):
        return subprocess.run([binary, path, "--intervals"], text=True, capture_output=True,
                              input="".join(json.dumps(v) + "\n" for v in items), timeout=30)
    result = replay([[[0, 0], [1, 0]], [[1, 0], [0, 1]], [[1, 0], [1, 0]]])
    assert result.returncode == 0, result.stderr
    line, forward, reverse = map(json.loads, result.stdout.splitlines())
    assert line["lift"] == dict(basis="line", parameters=[1, 0])
    assert forward["lift"]["basis"] == "angle"
    assert forward["lift"]["parameters"] == reverse["lift"]["parameters"][::-1]
    for bad in [[[0, 1], [0, 1]], [[0, 0], [0, 0]], [[1, 0], [-1, 1]]]:
        assert replay([bad]).returncode != 0


def test_boundary_ledger_detects_reversal_and_keeps_both_chords():
    edge = ((0., 0.), (1., 0.))
    chords = [(4, 0, edge), (4, 1, edge[::-1])]
    raw = geo.linestrings([e for _, _, e in chords])
    pieces = geo.linestrings([edge])
    result = directed_boundaries(
        Counter([edge]), Counter([edge[::-1]]), [edge], chords, raw, pieces, [0, 0], [0, 1]
    )
    assert result["contributions"] == 2 and result["forward"] == 1
    assert result["edge_lost"] == result["edge_extra"] == 1
    assert result["lost"] == result["extra"] == 2
    assert result["first_lost"] == (4, 0, 0., 1., "covered")
    assert result["first_extra"] == (4, 0, 1., 0., "covered")


@pytest.mark.parametrize(
    "reverse,shift,split", [(False, 0, False), (True, 0, True), (True, 1e6, False)]
)
def test_integral_is_independent_of_chord_count(tmp_path, reverse, shift, split):
    binary = os.environ.get("CAD_MIXED_COMPARE")
    if not binary:
        pytest.skip("set CAD_MIXED_COMPARE")
    doc = ezdxf.new()
    m = doc.modelspace()
    # Cubic arch x=3t, y=3t(1-t) with area 3/2 above its baseline.
    pts = [(shift + x, shift + y) for x, y in [(0, 0), (1, 1), (2, 1), (3, 0)]]
    m.add_open_spline(pts[::-1] if reverse else pts, knots=[2.0] * 4 + [7.0] * 4)
    m.add_line(pts[-1], pts[0])
    if split:
        m.add_line((shift + 1.5, shift - 1), (shift + 1.5, shift + 2))
    path = tmp_path / "arch.dxf"
    doc.saveas(path)
    raw = subprocess.check_output(
        [binary, path, "--detail"],
        input=b"[0,1,2]\n" if split else b"[0,1]\n",
        timeout=20,
    )
    out = json.loads(raw)["outcome"]
    geometry = out["geometry"]
    expected = [0.75, 0.75] if split else [1.5]
    assert geometry["integrated"] == pytest.approx(expected, abs=1e-12)
    assert [area for _, area in out["candidate"]] == pytest.approx(expected, abs=1e-12)
    for face in geometry["faces"]:
        assert face["sampled_area"] < face["area"]
        assert face["spline_delta"] > 0 and not face["spline_sampled"]
        assert face["area"] == pytest.approx(
            face["chord_area"] + face["spline_delta"], abs=1e-12
        )
    assert (
        json.loads(subprocess.check_output([binary, path], timeout=20))["faces"]
        == geometry["faces"]
    )


@pytest.mark.parametrize("weights", [(1, 2, 2, 1), (1, 10000, 1, 1)], ids=["integrated", "sampled"])
def test_weighted_spans_keep_review_marker(tmp_path, weights):
    binary = os.environ.get("CAD_MIXED_COMPARE")
    if not binary:
        pytest.skip("set CAD_MIXED_COMPARE")
    doc = ezdxf.new()
    m = doc.modelspace()
    m.add_rational_spline(
        [(0, 0), (1, 1), (2, 1), (3, 0)], weights, knots=[2.0] * 4 + [7.0] * 4
    )
    m.add_line((3, 0), (0, 0))
    path = tmp_path / "weighted.dxf"
    doc.saveas(path)
    result = json.loads(
        subprocess.check_output(
            [binary, path, "--detail"], input=b"[0,1]\n", timeout=20
        )
    )["outcome"]
    (face,) = result["geometry"]["faces"]
    if weights == (1, 2, 2, 1):
        # Integral of y dx over [0,1] for (6t-3t^3,6t-6t^2)/(1+3t-3t^2).
        root = math.sqrt(21)
        exact = 24/7 + 12*root/49 * math.log((root-3)/(root+3))
        assert result["status"] == "matched" and result["reason"] is None
        assert result["sampled_spline_faces"] == 0 and not face["spline_sampled"]
        assert result["geometry"]["integrated"] == pytest.approx([exact], abs=1e-12)
        assert face["sampled_area"] != pytest.approx(exact)
        assert face["sampled_area"] + face["spline_delta"] == pytest.approx(exact, abs=1e-12)
        return
    assert result["status"] == "review" and result["reason"] == "sampled_spline_area"
    assert result["sampled_spline_faces"] == 1 and result["geometry"]["integrated"] == [
        None
    ]
    assert face["spline_sampled"] and face["spline_delta"] is None
    assert face["area"] == face["sampled_area"]
