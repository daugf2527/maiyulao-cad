"""Phase 4 geometry edge-case ground-truth & pagination version-detection gate.

Covers:
  1. Discontinuous spline (full-multiplicity interior knot):
     - Exact analytic length (zero bridge across discontinuity).
     - Raster PNG + Vector PDF both render every continuous branch without disappearing
       and without drawing a spurious bridge across the jump.
  2. Cross-layer nested curved holes & islands (4-level alternating circles across layers):
     - Exact analytic Even-Odd net area within rel <= 1e-6 across measure, loops, and audit.
  3. Mirrored & non-uniformly scaled INSERT blocks (negative xscale with arcs, circles,
     ellipses, and bulge polylines): exact Jacobian analytic area & length parity.
  4. Non-rectangular PaperSpace viewports (L-shaped concave polygon + circular + bulge
     rounded-slot clip boundaries): exact analytic clipped area within <= 1e-3.
  5. Lossless cursor pagination version-change detection (`snapshot_version` / `--snapshot-version`)
     across both CLI and MCP `cad_query`, including equal-length rewrite with restored mtime.
"""
from __future__ import annotations

import importlib.util
import json
import math
import os
import subprocess
from pathlib import Path

import pytest
from PIL import Image

ezdxf = pytest.importorskip("ezdxf")

REPO_ROOT = Path(__file__).resolve().parents[1]


def _cli_bin() -> Path:
    for var in ("MAIYULAO_CAD_BIN", "CAD_BIN", "CADPEEK_CLI_BIN"):
        val = os.environ.get(var)
        if val:
            return Path(val)
    for rel in (
        "rust/cadpeek_rs/target/debug/maiyulao-cad",
        "rust/cadpeek_rs/target/release/maiyulao-cad",
    ):
        p = REPO_ROOT / rel
        if p.is_file():
            return p
    pytest.skip("maiyulao-cad CLI binary not found")


def _run_cli(*args: str, timeout: int = 60) -> tuple[int, dict | None, str]:
    if args and args[0] == "loops":
        args = ("measure", *args[1:], "--loops")
    cp = subprocess.run(
        [str(_cli_bin()), *args],
        capture_output=True,
        text=True,
        timeout=timeout,
    )
    js = None
    if cp.stdout.strip().startswith("{"):
        try:
            js = json.loads(cp.stdout)
        except json.JSONDecodeError:
            js = None
    return cp.returncode, js, cp.stderr


@pytest.mark.parametrize("kind", ["circle", "ellipse", "rect"])
@pytest.mark.parametrize("gap", [0., 1e-4, 1e-5, 1e-6, 1e-7])
@pytest.mark.parametrize("mirror", [False, True])
def test_narrow_nested_rings(tmp_path, kind, gap, mirror):
    doc = ezdxf.new("R2010", units=4)
    block = doc.blocks.new("RINGS")
    radii = [100., 100.*(1.-gap)]
    for r in radii[::-1] if mirror else radii:
        if kind == "circle":
            block.add_circle((0, 0), r)
        elif kind == "ellipse":
            block.add_ellipse((0, 0), (r, 0), .5)
        else:
            block.add_lwpolyline([(-r, -r), (r, -r), (r, r), (-r, r)], close=True)
    placement = {"xscale": -2., "yscale": .75, "rotation": 37.} if mirror else {}
    doc.modelspace().add_blockref("RINGS", (120, -20), dxfattribs=placement)
    path = tmp_path / "thin.dxf"
    doc.saveas(path)
    unit = {"circle": math.pi, "ellipse": math.pi/2, "rect": 4.}[kind]
    gross = unit*10000*(1.5 if mirror else 1.)
    expected = gross*gap*(2.-gap) if gap else gross
    values = []
    for action in ("measure", "loops", "audit"):
        rc, data, err = _run_cli(action, str(path), "--layout", "Model", "--no-rotate", "--json")
        assert rc == 0 and data and not data["loops_incomplete"], err
        suffix = "_cad" if action == "audit" else ""
        if action != "measure":
            assert data["total" if action == "loops" else "closed_loops_count"] == (2 if gap else 1)
        assert data["total_gross_area"+suffix] == pytest.approx(gross, rel=1e-11)
        values.append(data["total_net_area"+suffix])
        evidence = data["net_area_error"]
        raw = evidence["before_output_rounding"]
        assert raw == pytest.approx(expected, rel=1e-11, abs=1e-9)
        assert evidence["absolute_output_rounding"] == abs(raw - values[-1])
        assert evidence["bound_unavailable_reason"] == "placement_and_arithmetic_error_not_verified"
        assert "same_depth_union" not in evidence
    assert values[0] == values[1] == values[2]
    assert values[0] == pytest.approx(expected, rel=1e-11, abs=1e-9)


@pytest.mark.parametrize("kind", ["circle", "rect"])
def test_narrow_overlap_does_not_subtract(tmp_path, kind):
    doc = ezdxf.new("R2010", units=4)
    model = doc.modelspace()
    for x, r in [(0., 100.), (.00015, 99.9999)]:
        if kind == "circle":
            model.add_circle((x, 0), r)
        else:
            model.add_lwpolyline([(x-r, -r), (x+r, -r), (x+r, r), (x-r, r)], close=True)
    path = tmp_path / "overlap.dxf"
    doc.saveas(path)
    rc, data, err = _run_cli("loops", str(path), "--layout", "Model", "--no-rotate", "--json")
    assert rc == 0 and data and data["total"] == 2, err
    assert data["total_net_area"] == data["total_gross_area"]
    if kind == "rect":
        assert data["total_net_area"] == pytest.approx(40000 + .00005*199.9998, abs=1e-7)
    else:
        assert data["total_net_area"] == pytest.approx(math.pi*10000, rel=2e-6)


@pytest.mark.parametrize("view_height", [50, 200])
@pytest.mark.parametrize("case", ["separate", "overlap", "viewport_only", "filtered"])
def test_native_paper_loop_scope(tmp_path, view_height, case):
    doc = ezdxf.new("R2010", units=6)
    doc.layers.add("sheet")
    paper = doc.layout("Layout1")
    model = doc.modelspace()
    if case != "viewport_only":
        paper.add_lwpolyline([(0, 0), (4, 0), (4, 3), (0, 3)], close=True,
                             dxfattribs={"layer": "sheet"})
    model.add_lwpolyline([(0, 0), (10, 0), (10, 10), (0, 10)], close=True,
                         dxfattribs={"layer": "sheet"})
    model.add_text("100 m2", height=0.2, dxfattribs={"layer": "sheet"}).set_placement((5, 5))
    center = (2, 1.5) if case == "overlap" else (100, 100)
    vp = paper.add_viewport(center=center, size=(100, 100), view_center_point=(5, 5),
                            view_height=view_height)
    vp.dxf.id = 2
    path = tmp_path / "sheet.dxf"
    doc.saveas(path)
    args = ["--layer", "sheet"] if case == "filtered" else []
    results = []
    for action in ("measure", "loops", "audit"):
        rc, data, err = _run_cli(action, str(path), "--layout", "Layout1", "--no-rotate", "--json", *args)
        assert rc == 0 and data, err
        results.append(data)
    measure, loops, audit = results
    count = int(case != "viewport_only")
    expected = 12 * count
    layer = next(row for row in measure["by_layer"] if row["layer"] == "sheet")
    assert layer["closed_area"] == measure["total_net_area"] == loops["total_net_area"] == expected
    assert layer["total_length"] == 14 * count
    assert audit["total_net_area_cad"] == expected
    for result in results:
        assert result["net_area_error"]["before_output_rounding"] == expected
        assert result["net_area_error"]["absolute_output_rounding"] == 0
    assert audit["loops_total"] == audit["closed_loops_count"] == loops["total"] == count
    assert len(audit["top_loops"]) == audit["overlay_shapes_count"] == count
    assert audit["area_checks"] == []
    assert audit["area_checks_unavailable_reason"] == "paperspace_sheet_units_not_building_m2"
    if count:
        top, = audit["top_loops"]
        assert top["area_cad"] == loops["loops"][0]["area"] == 12
        assert top["label"] is None and top["area_m2"] is None
    for output in (measure, loops, audit["paper_space_breakdown"]):
        view, = output["viewports"]
        assert view["model"]["total_net_area"] == pytest.approx(100)
        assert view["paper_projected_net_area"] == pytest.approx(100 * (100 / view_height)**2)


def test_native_paper_gap_tolerance(tmp_path):
    doc = ezdxf.new("R2010")
    paper = doc.layout("Layout1")
    for start, end in [((0, 0), (6000, 0)), ((6000, 0.5), (6000, 4000)),
                       ((6000, 4000), (0, 4000)), ((0, 4000), (0, 0))]:
        paper.add_line(start, end)
    path = tmp_path / "gap.dxf"
    doc.saveas(path)
    for tol in ("0", "1"):
        areas = []
        for action in ("measure", "loops", "audit"):
            rc, data, err = _run_cli(action, str(path), "--layout", "Layout1", "--gap-tol", tol,
                                     "--no-rotate", "--json")
            assert rc == 0 and data, err
            areas.append(data["total_net_area_cad" if action == "audit" else "total_net_area"])
            if tol == "1" and action != "audit":
                assert data["gap_tol_applied"] == 1 and data["gap_snapped_count"] > 0
        assert areas[0] == areas[1] == areas[2]
        assert areas[0] == pytest.approx(24_000_000 if tol == "1" else 0, rel=1e-3)


@pytest.mark.parametrize("layout", ["Model", "Layout1"])
@pytest.mark.parametrize("scale", [1, 3])
@pytest.mark.parametrize("reverse", [True, False])
def test_loop_measurement_components(tmp_path, layout, scale, reverse):
    geometry = pytest.importorskip("shapely.geometry")
    doc = ezdxf.new("R2010", units=4)
    space = doc.layout(layout)
    keyhole = [(0, 0), (100, 0), (100, 100), (0, 100), (0, 50), (25, 50),
               (25, 75), (75, 75), (75, 25), (25, 25), (25, 50), (0, 50)]
    space.add_lwpolyline(keyhole[::-1] if reverse else keyhole, close=True)
    circle = space.add_circle((130, 0), 10)
    space.add_ellipse((160, 0), major_axis=(8, 0), ratio=0.5)
    path = tmp_path / "components.dxf"
    doc.saveas(path)

    def run(action, *flags):
        rc, data, err = _run_cli(action, str(path), "--layout", layout, "--no-rotate", "--json", *flags)
        assert rc == 0 and data, err
        return data

    args = ["--scale", str(scale)]
    loops = run("measure", "--loops", *args)
    sheet = layout != "Model"
    shape = geometry.box(0, 0, 100, 100).difference(geometry.box(25, 25, 75, 75))
    total = shape.area + math.pi * (100 + 32)
    assert loops["total_net_area"] == pytest.approx(total * scale**2, rel=1e-8)
    measured = run("measure", *args)
    audit = run("audit")
    assert measured["total_net_area"] == loops["total_net_area"]
    assert audit["total_net_area_cad"] == pytest.approx(total, rel=1e-8)
    assert measured["net_area_error"] == loops["net_area_error"]
    for result, factor, field in [(loops, scale**2, "total_net_area"), (audit, 1, "total_net_area_cad")]:
        evidence = result["net_area_error"]
        raw = evidence["before_output_rounding"]
        assert raw == pytest.approx(total * factor, rel=1e-8)
        assert evidence["absolute_output_rounding"] == abs(raw - result[field])
    outer, disk, ellipse = loops["loops"]
    for row in loops["loops"]:
        m = row["measurement"]
        assert m["scope"] == ("paper_xy_before_union" if sheet else "model_xy_before_union")
        assert m["sample_source_ref"] and m["source_records"] == 1
        assert m["scale"] == scale
        polygon = geometry.Polygon(row["vertices"])
        assert m["sampled_outer_area"] == pytest.approx(polygon.area * scale**2, rel=1e-10)
        assert m["sampled_outer_perimeter"] == pytest.approx(polygon.length * scale, rel=1e-10)
        area = m["sampled_outer_area"] - m["intrinsic_hole_area"] + m["area_correction"]
        assert area == pytest.approx(row["area"], rel=1e-10)
        assert m["sampled_outer_perimeter"] + m["perimeter_correction"] == pytest.approx(
            row["perimeter"], rel=1e-10)
    hole = outer["measurement"]
    assert hole["area_method"] == "even_odd_split" and hole["perimeter_method"] == "split_outer"
    assert hole["intrinsic_hole_area"] == pytest.approx(2500 * scale**2)
    assert hole["area_correction"] == pytest.approx(0, abs=1e-7)
    assert outer["area"] == pytest.approx(shape.area * scale**2)
    assert outer["perimeter"] == pytest.approx(shape.exterior.length * scale)
    # The ellipse reference uses the complete elliptic integral at eccentricity sqrt(3)/2.
    for row, area, perimeter in [(disk, 100 * math.pi, 20 * math.pi),
                                 (ellipse, 32 * math.pi, 38.7537928821907)]:
        m = row["measurement"]
        assert m["area_method"] == "placed_entity"
        assert m["area_correction"] > 0 and m["perimeter_correction"] > 0
        assert row["area"] == pytest.approx(area * scale**2, rel=1e-9)
        lo, hi = m["perimeter_bounds_before_roundoff"]
        assert lo <= perimeter * scale <= hi
        assert lo <= row["perimeter"] <= hi
    ref = disk["measurement"]["sample_source_ref"]
    assert ref.startswith(circle.dxf.handle + ".")
    entity = run("query", "--source", ref)["entity"]
    assert entity["source_ref"] == ref
    native = entity["native"]["geometry"]
    assert native["kind"] == "circular" and native["radius"] == 10
    page = run("measure", "--loops", "--no-vertices", "--limit", "2", *args)
    assert page["truncated"] and page["total"] == 3
    assert all(not row["vertices"] for row in page["loops"])
    assert [row["measurement"] for row in page["loops"]] == [outer["measurement"], disk["measurement"]]


@pytest.mark.parametrize("layout", ["Model", "Layout1"])
@pytest.mark.parametrize("reverse,duplicate", [(False, False), (True, False), (True, True)])
def test_clustered_chord_bounds(tmp_path, layout, reverse, duplicate):
    geometry = pytest.importorskip("shapely.geometry")
    doc = ezdxf.new("R2010", units=4)
    space = doc.layout(layout)
    gap = 5e-6
    # One short gap at the origin, well within the drawing's clustering tolerance.
    points = [(0, 0), (12, 0), (12, 8), (0, 8), (0, gap)]
    segments = list(zip(points, points[1:]))
    if reverse:
        segments = [(b, a) for a, b in reversed(segments)]
    for a, b in segments:
        space.add_line(a, b)
        if duplicate:
            space.add_line(b, a)
    path = tmp_path / "cluster.dxf"
    doc.saveas(path)
    original_length = geometry.LineString(points).length
    reference = geometry.Polygon(points).area
    for scale in (1, 3):
        rc, data, err = _run_cli("measure", str(path), "--loops", "--layout", layout,
                                 "--no-rotate", "--scale", str(scale), "--json")
        assert rc == 0 and data, err
        row, = data["loops"]
        assert row["endpoint_cluster"]["moved_edges"] == 2
        detail = row["measurement"]
        bound = detail["endpoint_movement_before_roundoff"]
        assert bound["scope"] == "flagged_chords_after_noding_before_union"
        assert bound["max_endpoint_shift"] == pytest.approx(scale * gap / 2, rel=1e-6)
        assert bound["chord_length_change_bound"] == pytest.approx(scale * gap, rel=1e-6)
        assert abs(row["perimeter"] - original_length * scale) <= bound["chord_length_change_bound"] + 1e-9
        change = abs(row["area"] - reference * scale**2)
        assert 0 < change <= bound["swept_area_bound"] + 1e-9
        assert bound["swept_area_bound"] == pytest.approx((12 + 8 - gap / 2) * gap / 4 * scale**2, rel=1e-6)


@pytest.mark.parametrize("nested", [False, True])
@pytest.mark.parametrize("distance", [2., 12., 19.99])
@pytest.mark.parametrize("sx,sy,angle", [(1., 1., 0), (-2., .75, 37)])
def test_union_sampling_evidence(tmp_path, nested, distance, sx, sy, angle, monkeypatch):
    doc = ezdxf.new("R2010", units=4)
    block = doc.blocks.new("OVERLAP")
    r = 10.
    for x in (0., distance):
        block.add_circle((x, 0), r)
    if nested:
        block.add_lwpolyline([(-20, -20), (40, -20), (40, 20), (-20, 20)], close=True)
    doc.modelspace().add_blockref("OVERLAP", (140, -30), dxfattribs={
        "xscale": sx, "yscale": sy, "rotation": angle})
    path = tmp_path / "affine.dxf"
    doc.saveas(path)
    half = math.acos(distance / (2 * r))
    intersection = r**2 * (2 * half - math.sin(2 * half))
    union = 2 * math.pi * r**2 - intersection
    target = (2400 - union if nested else union) * abs(sx * sy)
    values = []
    for action in ("measure", "loops", "audit"):
        trace = tmp_path / f"{action}.jsonl"
        monkeypatch.setenv("CADPEEK_TRACE_JSONL", str(trace))
        rc, data, err = _run_cli(action, str(path), "--layout", "Model", "--no-rotate", "--json")
        assert rc == 0 and data, err
        rows = [e["data"] for e in map(json.loads, trace.read_text().splitlines())
                if e["node"] == "area.union_sampling"]
        assert rows
        value = data["total_net_area_cad" if action == "audit" else "total_net_area"]
        values.append(value)
        for row in rows:
            assert row["scope"] == "same_depth_group_before_quantization"
            assert row["rings"] == row["disks"] == 2
            assert row["unavailable"] is None
            assert 0 < row["area_bound"] <= math.pi * r**2 * abs(sx * sy) * 8e-7
            assert abs(value - target) <= row["area_bound"] + 1e-8
        assert data["area_certainty"].lower() == "approximate"
        assert data["net_area_error"]["bound_unavailable_reason"] == "approximation_and_topology_error_not_verified"
        stats = data["net_area_error"]["same_depth_union"]
        assert stats["union_calls"] == stats["curved_groups"] == stats["covered_groups"] == 1
        assert stats["max_grid_step"] > 0
        assert stats["sampling_area_bound_before_quantization"] == rows[0]["area_bound"]
        assert stats["first_unavailable_reason"] is None
    assert values[0] == values[1] == values[2]


@pytest.mark.parametrize("r", [4., 10000.])
@pytest.mark.parametrize("tangent", [False, True])
def test_union_sampling_small_disk(tmp_path, r, tangent):
    doc = ezdxf.new("R2010", units=4)
    d = r + 1 if tangent else math.hypot(r, 1)
    doc.modelspace().add_circle((0, 0), r)
    doc.modelspace().add_circle((d, 0), 1)
    path = tmp_path / "small_disk.dxf"
    doc.saveas(path)
    expected = math.pi * (r * r + 1)
    if not tangent:
        # Orthogonal intersection. atan avoids cancellation for a small angle.
        expected -= r * r * math.atan(1 / r) + math.atan(r) - r
    rc, result, err = _run_cli("measure", str(path), "--layout", "Model", "--json")
    assert rc == 0 and result, err
    error = result["net_area_error"]
    stats = error["same_depth_union"]
    bound = stats["sampling_area_bound_before_quantization"]
    if tangent and stats["union_calls"] == 0:
        assert result["total_net_area"] == pytest.approx(expected, abs=error["absolute_output_rounding"] + math.ulp(expected))
    else:
        assert stats["covered_groups"] == 1 and 0 < bound <= math.pi * r**2 * 8e-7
        assert abs(error["before_output_rounding"] - expected) <= bound


@pytest.mark.parametrize("layout", ["Model", "Layout1"])
def test_union_precision_multiple_groups(tmp_path, monkeypatch, layout):
    monkeypatch.delenv("CADPEEK_TRACE_JSONL", raising=False)
    doc = ezdxf.new("R2010", units=4)
    space = doc.modelspace() if layout == "Model" else doc.layout(layout)
    for x in (0, 100):
        for offset in (0, 10):
            space.add_circle((x + offset, 0), 10)
    path = tmp_path / "unions.dxf"
    doc.saveas(path)

    def run(action, *args):
        rc, data, err = _run_cli(action, str(path), "--layout", layout, "--no-rotate", "--json", *args)
        assert rc == 0 and data, err
        return data["net_area_error"]["same_depth_union"]

    base = run("audit")
    assert base["union_calls"] == base["curved_groups"] == base["covered_groups"] == 2
    assert base["max_grid_step"] > 0
    key = "sampling_area_bound_before_quantization"
    assert base[key] > 0
    assert run("loops") == run("measure") == base
    selected = run("loops", "--bbox", "-15,-15,30,15")
    assert selected["union_calls"] == selected["curved_groups"] == 1
    assert selected[key] * 2 == pytest.approx(base[key])
    scaled = run("measure", "--scale", "3")
    assert run("measure", "--loops", "--scale", "3") == scaled
    assert scaled[key] == pytest.approx(9 * base[key])
    assert scaled["max_grid_step"] == pytest.approx(3 * base["max_grid_step"], abs=0)


@pytest.mark.parametrize("sign", [1, -1])
@pytest.mark.parametrize("sx,sy,angle", [(1., 1., 0), (-2., .75, 37)])
@pytest.mark.parametrize("nested", [False, True])
def test_union_sampling_with_bulge_arcs(tmp_path, monkeypatch, sign, sx, sy, angle, nested):
    doc = ezdxf.new("R2010", units=4)
    space = doc.blocks.new("MIXED")
    space.add_lwpolyline([(-10, 0, sign), (10, 0, sign)], format="xyb", close=True)
    space.add_circle((10, 0), 10)
    if nested:
        space.add_lwpolyline([(-20, -20), (40, -20), (40, 20), (-20, 20)], close=True)
    doc.modelspace().add_blockref("MIXED", (140, -30), dxfattribs={
        "xscale": sx, "yscale": sy, "rotation": angle})
    path = tmp_path / "bulge_overlap.dxf"
    doc.saveas(path)
    trace = tmp_path / "overlap.jsonl"
    monkeypatch.setenv("CADPEEK_TRACE_JSONL", str(trace))
    rc, data, err = _run_cli("loops", str(path), "--layout", "Model", "--no-rotate", "--json")
    assert rc == 0 and data, err
    rows = [e["data"] for e in map(json.loads, trace.read_text().splitlines())
            if e["node"] == "area.union_sampling"]
    assert rows and all(row["disks"] == 1 and row["rings"] == 2 for row in rows)
    union = 100 * (4 * math.pi / 3 + math.sqrt(3) / 2)
    target = (2400 - union if nested else union) * abs(sx * sy)
    for row in rows:
        assert row["segmented"] == 1 and row["unavailable"] is None
        assert 0 < row["area_bound"] < .0003 * abs(sx * sy)
        assert abs(data["total_net_area"] - target) <= row["area_bound"] + 1e-8
    assert all("endpoint_movement_before_roundoff" not in ring["measurement"] for ring in data["loops"])
    for action in ("measure", "audit"):
        rc, value, err = _run_cli(action, str(path), "--layout", "Model", "--no-rotate", "--json")
        assert rc == 0 and value, err
        assert value["total_net_area_cad" if action == "audit" else "total_net_area"] == data["total_net_area"]


@pytest.mark.parametrize("case", [
    "plain", "weighted", "reverse", "mirror", "split", "duplicate",
    "polyline", "repeated_line", "repeated_polyline", "tiny_bulge",
])
def test_union_sampling_spline_provenance(tmp_path, monkeypatch, case):
    geom = pytest.importorskip("shapely.geometry")
    doc = ezdxf.new("R2010", units=4)
    space = doc.blocks.new("CAP")
    w, h = (.5, 4.) if case == "weighted" else (1., 6.)
    controls = [(-4, 0), (0, h), (4, 0)]
    if case == "weighted":
        space.add_rational_spline(controls, weights=[1, w, 1], degree=2)
    else:
        space.add_open_spline(controls[::-1] if case == "reverse" else controls, degree=2)
    if case == "duplicate":
        space.add_open_spline(controls, degree=2)
    if case == "split":
        space.add_line((1.234, -1), (1.234, 6))
    if case in {"polyline", "repeated_polyline", "tiny_bulge"}:
        bulge = 1e-7 if case == "tiny_bulge" else 0.
        space.add_lwpolyline([(4, 0, bulge), (-4, 0, 0)], format="xyb")
    else:
        space.add_line((4, 0), (-4, 0))
    if case in {"repeated_line", "repeated_polyline"}:
        space.add_line((-4, 0), (4, 0))
    space.add_circle((4, 1), 2)
    sx, angle = (-2, 37) if case == "mirror" else (1, 0)
    doc.modelspace().add_blockref("CAP", (30, 10), dxfattribs={"xscale": sx, "rotation": angle})
    path = tmp_path / "spline_overlap.dxf"
    doc.saveas(path)
    trace = tmp_path / "spline_overlap.jsonl"
    monkeypatch.setenv("CADPEEK_TRACE_JSONL", str(trace))
    rc, data, err = _run_cli("loops", str(path), "--layout", "Model", "--no-rotate", "--json")
    assert rc == 0 and data, err
    rows = [e["data"] for e in map(json.loads, trace.read_text().splitlines())
            if e["node"] == "area.union_sampling"]
    assert rows
    reason = {"split": "unverified_spline_interval"}.get(case)
    stats = data["net_area_error"]["same_depth_union"]
    monkeypatch.delenv("CADPEEK_TRACE_JSONL")
    for action in ("measure", "audit"):
        rc, value, err = _run_cli(action, str(path), "--layout", "Model", "--no-rotate", "--json")
        assert rc == 0 and value, err
        assert value["total_net_area_cad" if action == "audit" else "total_net_area"] == data["total_net_area"]
        assert value["net_area_error"] == data["net_area_error"]
    if reason:
        assert all(e["area_bound"] is None and e["unavailable"] == reason for e in rows)
        assert stats["first_unavailable_reason"] == reason
        assert stats["sampling_area_bound_before_quantization"] is None
        assert stats["covered_groups"] < stats["curved_groups"]
        return
    assert stats["sampling_area_bound_before_quantization"] == rows[0]["area_bound"]

    # Independent rational quadratic evaluation and GEOS overlay at two resolutions.
    def reference(n):
        def point(t):
            a, b, c = (1-t)**2, 2*w*t*(1-t), t**2
            return (4*(c-a)/(a+b+c), h*b/(a+b+c))
        boundary = [point(i/n) for i in range(n + 1)]
        if case == "tiny_bulge":
            # Parabolic limit of the shallow return arc. Relative error O(bulge^2).
            boundary.extend((4-8*t, 16*bulge*t*(1-t)) for t in (i/n for i in range(1, n)))
        cap = geom.Polygon(boundary)
        disk = geom.Point(4, 1).buffer(2, quad_segs=n//4)
        return cap.union(disk).area * abs(sx)

    area = reference(32768)
    assert abs(area - reference(16384)) < 1e-6
    for row in rows:
        assert row["unavailable"] is None and row["recovered"] == 1
        assert 0 < row["area_bound"] < .02 * abs(sx)
        assert abs(data["total_net_area"] - area) <= row["area_bound"] + 1e-6


@pytest.mark.parametrize("angle,h", [(89.3, .99995), (91.25, .9999), (93.75, .99999)])
@pytest.mark.parametrize("sx,sy,rotation", [(1., 1., 0.), (-2., .75, 37.)])
@pytest.mark.parametrize("reverse", [False, True])
def test_arc_spline_hidden_crossings(tmp_path, monkeypatch, angle, h, sx, sy, rotation, reverse):
    doc = ezdxf.new("R2010", units=4)
    block = doc.blocks.new("LENS")
    block.add_arc((0, 0), 100, 0, 180)
    t = math.radians(angle)
    controls = [(100 * (h*math.cos(t) + k*math.sin(t)),
                 100 * (h*math.sin(t) - k*math.cos(t)), 0) for k in (-.1, .1)]
    block.add_open_spline(controls[::-1] if reverse else controls, degree=1)
    doc.modelspace().add_blockref("LENS", (160, -30), dxfattribs={
        "xscale": sx, "yscale": sy, "rotation": rotation})
    path = tmp_path / "arc_crossing.dxf"
    doc.saveas(path)
    expected = 10000 * abs(sx * sy) * (math.acos(h) - h * math.sqrt(1 - h*h))
    values = []
    for action in ("measure", "loops", "audit"):
        trace = tmp_path / f"{action}.jsonl"
        monkeypatch.setenv("CADPEEK_TRACE_JSONL", str(trace))
        rc, data, err = _run_cli(action, str(path), "--layout", "Model", "--no-rotate", "--json")
        assert rc == 0 and data and not data["loops_incomplete"], err
        rows = [e["data"] for e in map(json.loads, trace.read_text().splitlines())
                if e["node"] == "topo.lens_roots"]
        assert rows
        for row in rows:
            hits = row["lens"]["hits"]
            assert len(hits) == 2 and 0 < hits[0]["local"] < hits[1]["local"] < 1
            assert max(hit["residual"] for hit in hits) < 1e-10
            assert row["lens"]["area"] == pytest.approx(expected, abs=1e-9)
        if action == "loops":
            assert data["total"] == 1
            assert data["loops"][0]["measurement"]["source_records"] >= 2
            check = data["loops"][0]["measurement"]["arc_spline_check"]
            assert check["status"] == "two_crossings"
            assert check["spline_chords"] == 1
            assert check["scaled_area_before_union"] == pytest.approx(expected, abs=1e-9)
            assert check["hits_scene_xy"] == rows[0]["lens"]["hits"]
            assert check["max_vertex_residual_scene"] < 1e-10
        values.append(data["total_net_area_cad" if action == "audit" else "total_net_area"])
    assert values[0] == values[1] == values[2]
    assert values[0] == pytest.approx(expected, abs=1e-9)


@pytest.mark.parametrize("degree", [1, 2, 3])
def test_hidden_arc_lens_subtracted_from_outer_ring(tmp_path, degree):
    doc = ezdxf.new("R2010", units=4)
    model = doc.modelspace()
    model.add_lwpolyline([(-110, -10), (110, -10), (110, 110), (-110, 110)], close=True)
    model.add_arc((0, 0), 100, 0, 180)
    h = .9999
    t = math.radians(91.25)
    controls = [(100 * (h*math.cos(t) + k*math.sin(t)),
                 100 * (h*math.sin(t) - k*math.cos(t)), 0)
                for k in [-.1 + .2*i/degree for i in range(degree + 1)]]
    model.add_open_spline(controls, degree=degree)
    path = tmp_path / "lens_hole.dxf"
    doc.saveas(path)
    hole = 10000 * (math.acos(h) - h * math.sqrt(1 - h*h))
    for action in ("measure", "loops", "audit"):
        rc, data, err = _run_cli(action, str(path), "--layout", "Model", "--no-rotate", "--json")
        assert rc == 0 and data and not data["loops_incomplete"], err
        if action == "loops":
            assert data["total"] == 2
        area = data["total_net_area_cad" if action == "audit" else "total_net_area"]
        assert area == pytest.approx(220 * 120 - hole, abs=1e-6)


@pytest.mark.parametrize("case,reason", [
    ("crossing", None), ("duplicate", "multiple_contributors"),
    ("different_z", "different_planes"), ("weighted", None),
])
def test_arc_spline_loop_evidence(tmp_path, case, reason):
    doc = ezdxf.new("R2010", units=4)
    model = doc.modelspace()
    model.add_arc((0, 0), 100, 0, 180)
    z = 2 if case == "different_z" else 0
    if case == "weighted":
        model.add_rational_spline([(-150, 50, z), (0, 40, z), (150, 50, z)],
                                  weights=[1, .5, 1], degree=2)
    else:
        for _ in range(2 if case == "duplicate" else 1):
            model.add_open_spline([(-150, 50, z), (150, 50, z)], degree=1)
    path = tmp_path / "boundary.dxf"
    doc.saveas(path)
    rc, data, err = _run_cli("measure", str(path), "--loops", "--no-vertices", "--json")
    assert rc == 0 and data and data["total"] == 1, err
    check = data["loops"][0]["measurement"]["arc_spline_check"]
    if reason:
        assert check == {"status": "unverified", "reason": reason}
        return
    assert check["status"] == "two_crossings"
    expected = 10000 * (math.pi / 3 - math.sqrt(3) / 4)
    if case == "weighted":
        # s=2t-1, x=600s/(3+s²), y=(140+60s²)/(3+s²). Integrate y dx
        # independently of the runtime Green integral and subtract from the arc.
        import numpy as np
        z, = [r for r in np.roots([-6400, 316800, -70400]) if 0 < r < 1]
        u = math.sqrt(z)
        x = 600*u/(3+z)
        nodes, weights = np.polynomial.legendre.leggauss(64)
        s = u*nodes
        y = (140+60*s*s)/(3+s*s)
        dx = 600*(3-s*s)/(3+s*s)**2
        expected = x*math.sqrt(10000-x*x) + 10000*math.asin(x/100) - u*np.dot(weights, y*dx)
        assert check["spline_chords"] > 1
        assert check["max_vertex_residual_scene"] < 1e-10
        assert [p["local"] for p in check["hits_scene_xy"]] == pytest.approx(
            [(1-u)/2, (1+u)/2], abs=1e-12)
    assert check["scaled_area_before_union"] == pytest.approx(expected, abs=1e-8)
    assert data["total_net_area"] == pytest.approx(expected, abs=1e-8)
    for kind in ("arc", "spline"):
        ref = check[f"{kind}_source_ref"]
        rc, source, err = _run_cli("query", str(path), "--source", ref, "--json")
        assert rc == 0 and source["entity"]["source_ref"] == ref, err
        assert source["entity"]["etype"] == kind.upper()


@pytest.mark.parametrize("weight", [.5, 1.5, 2.])
@pytest.mark.parametrize("h", [.9999, .99999])
def test_arc_spline_weighted_narrow_segment(tmp_path, weight, h):
    doc = ezdxf.new("R2010", units=4)
    model = doc.modelspace()
    model.add_arc((0, 0), 100, 0, 180)
    t = math.radians(91.25)
    points = [(100*(h*math.cos(t)+x*math.sin(t)),
               100*(h*math.sin(t)-x*math.cos(t)), 0) for x in (-.1, 0., .1)]
    model.add_rational_spline(points, weights=[1, weight, 1], degree=2)
    path = tmp_path / "segment.dxf"
    doc.saveas(path)
    expected = 10000*(math.acos(h)-h*math.sqrt(1-h*h))
    for action in ("loops", "measure", "audit"):
        rc, data, err = _run_cli(action, str(path), "--layout", "Model", "--no-rotate", "--json")
        assert rc == 0 and data and not data["loops_incomplete"], err
        if action == "loops":
            assert data["total"] == 1
            check = data["loops"][0]["measurement"]["arc_spline_check"]
            assert check["status"] == "two_crossings"
            assert check["max_vertex_residual_scene"] < 1e-10
        area = data["total_net_area_cad" if action == "audit" else "total_net_area"]
        assert area == pytest.approx(expected, abs=1e-10)


@pytest.mark.parametrize("degree", [2, 3])
@pytest.mark.parametrize("a,ratio,reverse", [
    *[(a, 1., False) for a in (.0001, .001, .005, .02, .1)],
    *[(.02, r, rev) for r in (.75, 1.5) for rev in (False, True)],
    (.02, 1., True),
])
def test_arc_parabola_hidden_area(tmp_path, monkeypatch, degree, a, ratio, reverse):
    # Circle and y = h + a*x^2 intersect at x = +/-w. Rotate the pair
    # between arc samples, with the parabola asymmetric in its parameter.
    w = .006
    h = math.sqrt(1 - w*w) - a*w*w
    u, v = -.07, .13
    points = [(u, h + a*u*u), ((u+v)/2, h + a*u*v), (v, h + a*v*v)]
    if degree == 3:
        p, q, r = points
        points = [p, tuple((i+2*j)/3 for i, j in zip(p, q)),
                  tuple((i+2*j)/3 for i, j in zip(r, q)), r]
    t = math.radians(91.25)
    controls = [(100*(y*math.cos(t) + x*math.sin(t)),
                 100*(y*math.sin(t) - x*math.cos(t)), 0) for x, y in points]
    doc = ezdxf.new("R2010", units=4)
    model = doc.blocks.new("CURVE")
    model.add_arc((0, 0), 100, 0, 180)
    if ratio == 1.:
        model.add_open_spline(controls[::-1] if reverse else controls, degree=degree)
    else:
        # Geometric weights reparameterize the same polynomial parabola.
        model.add_rational_spline(controls[::-1] if reverse else controls,
                                  weights=[ratio**i for i in range(degree+1)], degree=degree)
    factor = 1.5 if reverse else 1.
    placement = {"xscale": -2., "yscale": .75, "rotation": 37.} if reverse else {}
    doc.modelspace().add_blockref("CURVE", (0, 0), dxfattribs=placement)
    path = tmp_path / "parabola.dxf"
    doc.saveas(path)
    expected = factor * 10000 * (math.asin(w) + w*math.sqrt(1-w*w) - 2*h*w - 2*a*w**3/3)
    params = [(-w-u)/(v-u), (w-u)/(v-u)]
    if reverse:
        params = [1-p for p in params[::-1]]
    params = [p/(ratio+(1-ratio)*p) for p in params]
    for action in ("loops", "measure", "audit"):
        trace = tmp_path / f"{action}-{a}.jsonl"
        monkeypatch.setenv("CADPEEK_TRACE_JSONL", str(trace))
        rc, data, err = _run_cli(action, str(path), "--layout", "Model", "--no-rotate", "--json")
        assert rc == 0 and data and not data["loops_incomplete"], err
        events = [e["data"] for e in map(json.loads, trace.read_text().splitlines())
                  if e["node"] == "topo.lens_roots"]
        assert events
        for event in events:
            if a == .1:
                assert event["chords"] == 2
            assert [hit["local"] for hit in event["lens"]["hits"]] == pytest.approx(
                params, abs=1e-10)
        if action == "loops":
            check = data["loops"][0]["measurement"]["arc_spline_check"]
            assert check["status"] == "two_crossings"
            assert check["spline_chords"] == events[0]["chords"]
            assert check["hits_scene_xy"] == events[0]["lens"]["hits"]
            assert check["scaled_area_before_union"] == pytest.approx(expected, abs=1e-10)
            rc, scaled, err = _run_cli("measure", str(path), "--loops", "--scale", "3",
                                       "--no-vertices", "--layout", "Model", "--no-rotate", "--json")
            assert rc == 0 and scaled and not scaled["loops"][0]["vertices"], err
            report = scaled["loops"][0]["measurement"]["arc_spline_check"]
            assert report["scaled_area_before_union"] == pytest.approx(9 * expected, abs=1e-9)
            assert report["hits_scene_xy"] == check["hits_scene_xy"]
        area = data["total_net_area_cad" if action == "audit" else "total_net_area"]
        assert area == pytest.approx(expected, abs=1e-10)


@pytest.mark.parametrize("weighted", [False, True])
@pytest.mark.parametrize("case", ["tangent", "gap", "other_height", "duplicate", "outside_arc"])
def test_arc_spline_does_not_introduce_false_face(tmp_path, monkeypatch, case, weighted):
    doc = ezdxf.new("R2010", units=4)
    model = doc.modelspace()
    model.add_arc((0, 0), 100, 0, 80 if case == "outside_arc" else 180)
    t = math.radians(91.25)
    h = {"tangent": 1., "gap": 1.0001}.get(case, .9999)
    controls = [(100 * (h*math.cos(t) + k*math.sin(t)),
                 100 * (h*math.sin(t) - k*math.cos(t)),
                 1. if case == "other_height" else 0.) for k in (-.1, .1)]
    for pts in [controls, controls[::-1]] if case == "duplicate" else [controls]:
        if weighted:
            mid = tuple((a+b)/2 for a, b in zip(*pts))
            model.add_rational_spline([pts[0], mid, pts[1]], weights=[1, .5, 1], degree=2)
        else:
            model.add_open_spline(pts, degree=1)
    path = tmp_path / "no_lens.dxf"
    doc.saveas(path)
    trace = tmp_path / "no_lens.jsonl"
    monkeypatch.setenv("CADPEEK_TRACE_JSONL", str(trace))
    rc, data, err = _run_cli("loops", str(path), "--layout", "Model", "--no-rotate", "--json")
    assert rc == 0 and data, err
    assert data["total"] == 0 and data["total_net_area"] == 0
    events = list(map(json.loads, trace.read_text().splitlines()))
    assert all(e["node"] != "topo.lens_roots" for e in events)
    reason = {"other_height": "different_planes", "duplicate": "competing_source",
              "tangent": "ambiguous_contact"}.get(case)
    if reason:
        assert any(e["node"] == "topo.lens_fallback" and e["data"]["reason"] == reason
                   for e in events)


def test_loop_measurement_union_scope(tmp_path):
    geometry = pytest.importorskip("shapely.geometry")
    doc = ezdxf.new("R2010", units=0)
    model = doc.modelspace()
    doc.layers.add("inside")
    a = geometry.box(0, 0, 6, 4)
    b = geometry.box(4, 0, 10, 4)
    for polygon in (a, b):
        model.add_lwpolyline(list(polygon.exterior.coords)[:-1], close=True, dxfattribs={"layer": "inside"})
    model.add_circle((25, 25), 2)
    path = tmp_path / "union.dxf"
    doc.saveas(path)
    for flags in (["--layer", "inside"], ["--bbox", "0,0,10,4"]):
        for action in ("measure", "loops", "audit"):
            rc, data, err = _run_cli(action, str(path), "--no-rotate", "--json", *flags)
            assert rc == 0 and data, err
            assert data["total_net_area_cad" if action == "audit" else "total_net_area"] == pytest.approx(
                a.union(b).area)
            if action == "loops":
                assert sum(r["measurement"]["sampled_outer_area"] for r in data["loops"]) == 48
                assert all(r["area_m2"] is None for r in data["loops"])


@pytest.mark.parametrize("units,factor", [(0, None), (4, .001), (21, 1200 / 3937)])
@pytest.mark.parametrize("scale", [1., 3.141592653589793])
def test_explicit_scale_on_nested_affine_loops(tmp_path, units, factor, scale):
    doc = ezdxf.new("R2010", units=units)
    block = doc.blocks.new("RECT")
    width = 10.123456789054
    block.add_lwpolyline([(0, 0), (width, 0), (width, 5), (0, 5)], close=True)
    nested = doc.blocks.new("WRAPPER")
    nested.add_blockref("RECT", (3, 4), dxfattribs={"xscale": -2, "yscale": 3})
    doc.modelspace().add_blockref("WRAPPER", (40, 80), dxfattribs={"rotation": 30})
    drawing = tmp_path / "scale.dxf"
    doc.saveas(drawing)
    def run(*args):
        rc, data, err = _run_cli("measure", str(drawing), "--layout", "Model",
                                 "--no-rotate", "--json", *args)
        assert rc == 0 and data, err
        return data
    raw = run("--loops")
    args = ["--scale", str(scale)]
    summary = run(*args)
    full = run("--loops", *args)
    for key in ("total_net_area", "total_gross_area", "total_net_area_m2",
                "area_m2_confidence", "area_m2_unavailable_reason",
                "header_insunits_area_m2", "scale_source"):
        assert full.get(key) == summary.get(key), key
    row, = full["loops"]
    assert row["vertices"] == raw["loops"][0]["vertices"]
    assert row["area"] == full["total_net_area"] == pytest.approx(30 * width * scale**2)
    assert row["perimeter"] == pytest.approx((4 * width + 30) * scale)
    if scale == 1.:
        # Dimensionless identity scale adds zero unit evidence.
        assert full["scale_source"] == "uncalibrated"
        assert full["area_m2_unavailable_reason"] == "no_calibrating_dimensions"
        assert full.get("total_net_area_m2") is None and row.get("area_m2") is None
        if factor is None:
            assert full["area_m2_confidence"] == "unavailable"
        else:
            assert full["area_m2_confidence"] == "header_declared_unverified"
            assert full["header_insunits_area_m2"] == pytest.approx(30 * width * (scale * factor)**2)
        override = run("--loops", "--unit", "cm", *args)
        assert override["scale_source"] == "explicit_override"
        assert override["total_net_area_m2"] == pytest.approx(30 * width * (scale * .01)**2)
    else:
        assert full["scale_source"] == "manual_scale_header_unverified"
        if factor is None:
            assert full.get("total_net_area_m2") is None and row.get("area_m2") is None
            assert full["area_m2_unavailable_reason"] == "unitless_header_requires_explicit_unit"
            assert full["area_m2_confidence"] == "unavailable"
            override = run("--loops", "--unit", "cm", *args)
            assert override["scale_source"] == "explicit_override"
            assert override["total_net_area_m2"] == pytest.approx(30 * width * (scale * .01)**2)
        else:
            assert full["area_m2_confidence"] == "header_declared_unverified"
            assert full["total_net_area_m2"] == row["area_m2"] == pytest.approx(30 * width * (scale * factor)**2)


def test_manual_scale_does_not_stack_on_dimlfac_zones(tmp_path):
    doc = ezdxf.new("R2010", units=4)
    model = doc.modelspace()
    for ox, dimlfac in ((0, 1.0), (3000, 50.0)):
        model.add_lwpolyline([(ox, 0), (ox + 1000, 0), (ox + 1000, 1000), (ox, 1000)], close=True)
        for p2, angle, base in (((ox + 1000, 0), 0, (ox, -100)), ((ox, 1000), 90, (ox - 100, 0))):
            model.add_linear_dim(base=base, p1=(ox, 0), p2=p2, angle=angle,
                                 override={"dimlfac": dimlfac}).render()
    drawing = tmp_path / "zones.dxf"
    doc.saveas(drawing)

    def zones(*args):
        runs = []
        for mode in ((), ("--loops",)):
            rc, data, err = _run_cli("measure", str(drawing), "--layout", "Model",
                                     "--no-rotate", "--json", *mode, *args)
            assert rc == 0 and data, err
            assert data["area_m2_unavailable_reason"] == "multi_scale_modelspace"
            assert data.get("total_net_area_m2") is None
            runs.append({z["dimlfac"]: z for z in data["scale_zones"]})
        assert runs[0] == runs[1]
        return runs[0]

    plain = zones()
    assert plain[1.0]["net_area_m2"] == pytest.approx(1.0)
    assert plain[50.0]["net_area_m2"] == pytest.approx(2500.0)
    assert zones("--scale", "1") == plain
    scaled = zones("--scale", "2")
    for dimlfac in (1.0, 50.0):
        assert scaled[dimlfac]["net_area_cad"] == pytest.approx(4 * plain[dimlfac]["net_area_cad"])
    # The header-based zone keeps the existing factor-times-header conversion.
    assert scaled[1.0]["net_area_m2"] == pytest.approx(4.0)
    # DIMLFAC already calibrates this zone, so a manual factor needs an explicit unit.
    assert scaled[50.0].get("net_area_m2") is None


@pytest.mark.parametrize("hn,bn,base,outer", [
    ((0, 1, 0), (0, 1, 0), (0, 0, 0), False),
    ((0, 0, 1), (0, .8, .6), (0, 0, 0), False),
    ((0, .8, .6), (0, .8, .6), (0, 0, 0), False),
    ((0, 0, 1), (0, 0, 1), (0, 0, 0), False),
    ((0, .8, .6), (0, .8, .6), (1, 2, 3), True),
])
def test_hatch_placement_before_xy_projection(tmp_path, hn, bn, base, outer):
    doc = ezdxf.new("R2010", units=4)
    block = doc.blocks.new("H", base_point=base)
    h = block.add_hatch(color=1, dxfattribs={"extrusion": hn, "elevation": (0, 0, 7)})
    h.paths.add_polyline_path([(1, 2), (5, 2), (5, 7), (1, 7)], is_closed=True)
    parent = doc.blocks.new("P") if outer else doc.modelspace()
    parent.add_blockref("H", (10, 20, 30), dxfattribs={"extrusion": bn})
    if outer:
        doc.modelspace().add_blockref("P", (3, 7, 4), dxfattribs={
            "rotation": 27, "xscale": -2, "yscale": 3, "extrusion": (0, .6, .8),
        })
    file = tmp_path / "plane.dxf"
    doc.saveas(file)
    decoded = ezdxf.readfile(file)
    ref, = decoded.modelspace().query("INSERT")
    matrix = ref.matrix44()
    if outer:
        child, = decoded.blocks["P"].query("INSERT")
        matrix = child.matrix44() @ matrix
    src, = decoded.blocks["H"].query("HATCH")
    xy = [matrix.transform(src.ocs().to_wcs((x, y, src.dxf.elevation.z))).xy
          for x, y, _ in src.paths[0].vertices]
    from ezdxf.math import area
    expected = area(xy)
    assert expected > 0
    bounds = [op(p[i] for p in xy) for op in (min, max) for i in (0, 1)]

    def call(action, *args):
        rc, data, err = _run_cli(action, str(file), "--layout", "Model", "--no-rotate", "--json", *args)
        assert rc == 0 and data["ok"], (data, err)
        return data

    row, = call("query", "--include-points")["entities"]
    assert row["bbox"] == pytest.approx(bounds)
    for actual, point in zip(row["points"][:4], xy, strict=True):
        assert actual == pytest.approx(tuple(point)[:2])
    assert row["area"] == pytest.approx(expected)
    for action in ("measure", "loops"):
        assert call(action)["hatch_area"] == pytest.approx(expected)
    image = tmp_path / "plane.png"
    result = call("render", "-o", str(image), "--theme", "color", "--max-px", "480")
    # Output metadata follows the inspect bbox contract (#889): each axis keeps four significant
    # digits of its own extent and rounds outward. Query points stay at full precision.
    published = result["bbox"]
    for axis in (0, 1):
        lo, hi = bounds[axis], bounds[axis + 2]
        step = 10.0 ** -min(6, max(2, 3 - math.floor(math.log10(hi - lo))))
        noise = 1e-9 * max(1.0, abs(lo), abs(hi))  # ezdxf vs Scene IR transform noise
        assert lo - step - noise < published[axis] <= lo + noise
        assert hi - noise <= published[axis + 2] < hi + step + noise
    with Image.open(image) as rgb:
        red, green, blue = rgb.convert("RGB").getpixel((rgb.width // 2, rgb.height // 2))
        assert red > max(green, blue) + 40
    pdf = call("render", "-o", str(tmp_path / "plane.pdf"), "--theme", "color")
    assert pdf["pages"][0]["bbox"] == result["bbox"]


@pytest.mark.parametrize("direction", [(0, 1, 0), (0, .8, .6), (0, 0, 1)])
def test_viewport_single_projection_with_z_target(tmp_path, direction):
    from ezdxf.math import OCS, Vec3
    doc = ezdxf.new("R2010", units=4)
    psp = doc.layouts.get("Layout1")
    vp = psp.add_viewport(center=(100, 100), size=(100, 100),
                          view_center_point=(1, 2), view_height=50)
    vp.dxf.status = 2
    vp.dxf.id = 2
    vp.dxf.view_direction_vector = direction
    vp.dxf.view_target_point = (11, 19, 31)
    vp.dxf.view_twist_angle = 30
    basis = OCS(direction)
    raw = [Vec3(-7, 5, 0), Vec3(9, 5, 0)]
    a, b = [basis.to_wcs(p) + vp.dxf.view_target_point for p in raw]
    doc.modelspace().add_line(a, b, dxfattribs={"color": 1})
    file = tmp_path / "side.dxf"
    doc.saveas(file)
    # VIEWPORT group 12 (view center) lives in the twisted DCS: paper = center + s * (Rz(+twist) *
    # dcs(P - target) - view_center), i.e. content turns counter-clockwise by the twist on paper.
    expected = [(p.rotate_deg(30) - Vec3(1, 2, 0)) * 2 + Vec3(100, 100, 0) for p in raw]
    if direction == (0, 0, 1):
        # ezdxf's top-view model->paper matrix is an independent oracle for the same convention.
        oracle = vp.get_transformation_matrix()
        for wcs, point in zip((a, b), expected, strict=True):
            assert oracle.transform(wcs).isclose(point, abs_tol=1e-9)
    def call(action, *args):
        rc, data, err = _run_cli(action, str(file), "--layout", "Layout1", "--no-rotate", "--json", *args)
        assert rc == 0 and data["ok"], (data, err)
        return data
    if direction != (0, 0, 1):
        measured = call("measure")
        view, = measured["viewports"]
        assert "non_plan_viewport" in view["degraded_reasons"]
        assert "viewport_model_clip_unavailable" in view["degraded_reasons"]
        assert view["clip_model_polygon"] == []
        for item in (view["model"], measured["model_visible_union"]):
            assert item["total_net_area"] is None
            assert item["area_certainty"] != "exact"
    row, = call("query", "--type", "LINE", "--include-points")["entities"]
    for actual, point in zip(row["points"], expected, strict=True):
        assert actual == pytest.approx((point.x, point.y))
    image = tmp_path / "side.png"
    result = call("render", "-o", str(image), "--theme", "color", "--max-px", "720")
    with Image.open(image) as png:
        rgb = png.convert("RGB")
        for t in (.15, .5, .85):
            p = expected[0].lerp(expected[1], t)
            dx, dy = p.x - result["scene_anchor"][0], p.y - result["scene_anchor"][1]
            x, y = [round(v + u * dx + w * dy)
                    for v, (u, w) in zip(result["pixel_anchor"], result["pixel_basis"], strict=True)]
            colors = rgb.crop((x-3, y-3, x+4, y+4)).getcolors(49)
            assert any(r > max(g, b) + 20 for _, (r, g, b) in colors)


@pytest.mark.parametrize("angle", [0, 30, 90, -90])
def test_viewport_twist_inverse_moves_clip_with_view_center(tmp_path, angle):
    from ezdxf.math import Vec3
    doc = ezdxf.new("R2010", units=4)
    center = Vec3(40, 12, 0)
    target = Vec3(20, -10, 0)
    vp = doc.layouts.get("Layout1").add_viewport(center=(100, 100), size=(100, 100),
        view_center_point=(center.x, center.y), view_height=10)
    vp.dxf.id = vp.dxf.status = 2
    vp.dxf.view_target_point = target
    vp.dxf.view_twist_angle = angle
    # The DCS view center maps back to model space through Rz(-twist); ezdxf's model->paper
    # matrix must land that model point on the viewport centre.
    point = target + center.rotate_deg(-angle)
    assert vp.get_transformation_matrix().transform(point).isclose((100, 100, 0), abs_tol=1e-9)
    msp = doc.modelspace()
    msp.add_lwpolyline([(point.x+x, point.y+y) for x,y in
        [(-2,-1), (2,-1), (2,1), (-2,1)]], close=True)
    if angle:
        # Negative control: the mirrored-twist position lands far outside the 100x100 clip
        # (|R(2*twist)*c - c| * 10 >= 418 paper units) and must contribute nothing. It is a
        # 2x2 square (area 4), so a sign flip shows up as 4 instead of 8.
        decoy = target + center.rotate_deg(angle)
        msp.add_lwpolyline([(decoy.x+x, decoy.y+y) for x,y in
            [(-1,-1), (1,-1), (1,1), (-1,1)]], close=True)
    file = tmp_path / "inverse.dxf"
    doc.saveas(file)
    rc, data, err = _run_cli("measure", str(file), "--layout", "Layout1", "--no-rotate", "--json")
    assert rc == 0 and data["ok"], (data, err)
    view, = data["viewports"]
    assert view["model"]["total_net_area"] == pytest.approx(8)
    assert data["model_visible_union"]["total_net_area"] == pytest.approx(8)


@pytest.mark.parametrize("ccw", [True, False])
@pytest.mark.parametrize("kind", ["circle", "ellipse", "segment", "ring", "bulge"])
def test_hatch_curve_area_and_source(tmp_path, ccw, kind):
    doc = ezdxf.new("R2018", units=4)
    block = doc.blocks.new("FILL")
    hatch = block.add_hatch()
    expected = 25 * math.pi
    if kind == "bulge":
        b = 1 if ccw else -1
        hatch.paths.add_polyline_path([(5, 0, b), (-5, 0, b)], is_closed=True, flags=1)
    else:
        path = hatch.paths.add_edge_path(flags=1)
        if kind == "ellipse":
            path.add_ellipse((0, 0), (4, 3), .4, 0, 360, ccw)
            expected = 10 * math.pi
        elif kind == "segment":
            path.add_arc((0, 0), 5, 0, 90, ccw)
            path.add_line(*([(0, 5), (5, 0)] if ccw else [(5, 0), (0, 5)]))
            expected = 25 * (math.pi / 4 - .5)
        else:
            path.add_arc((0, 0), 5, 0, 360, ccw)
            if kind == "ring":
                hatch.paths.add_edge_path(flags=16).add_arc((0, 0), 3, 0, 360, not ccw)
                expected -= 9 * math.pi
    doc.modelspace().add_blockref("FILL", (40, 60), dxfattribs={
        "xscale": -2, "yscale": 3, "rotation": 29})
    expected *= 6
    file = tmp_path / "fill.dxf"
    doc.saveas(file)

    def call(action, *args):
        rc, result, err = _run_cli(action, str(file), "--layout", "Model", "--no-rotate", "--json", *args)
        assert rc == 0 and result["ok"], (result, err)
        return result

    for action in ("measure", "loops"):
        assert call(action)["hatch_area"] == pytest.approx(expected, rel=1e-6)
    row, = call("query", "--source", hatch.dxf.handle)["entities"]
    detail = call("query", "--source", row["source_ref"])
    assert detail["entity"] == row
    raw = detail["hatch_boundary"]["paths"]
    assert raw[0]["flags"] & 1
    edge = raw[0]["edges"][0]
    if kind == "bulge":
        assert edge["vertices_xy_bulge"][0][2] == b
    else:
        assert edge["ccw"] is ccw
    projection = row["projection"]
    assert projection["fallback_reason"] is None
    assert projection["point_count"] < 100
    if kind in ("circle", "ellipse"):
        assert projection["method"] == "kurbo_full_conic"
    assert projection["sampled_area_xy"] < expected * .999
    corrected = projection["sampled_area_xy"] + projection["area_correction_xy"]
    assert corrected == pytest.approx(expected, rel=1e-6)
    measured = call("measure", "--source", row["source_ref"])
    assert measured["area_xy"] == corrected
    assert measured["length_3d"] is None


@pytest.mark.parametrize("style,expected", [(0, 77), (1, 73), (2, 109)])
@pytest.mark.parametrize("far", [100, 10**10])
@pytest.mark.parametrize("reverse", [False, True])
def test_hatch_area_across_components(tmp_path: Path, style, expected, far, reverse):
    doc = ezdxf.new("R2018", units=4)
    hatch = doc.modelspace().add_hatch(color=1)
    hatch.dxf.hatch_style = style
    # Shell 100, hole 36, island 4 and independent shell 9.
    for x, y, w, flag in [(0, 0, 10, 1), (2, 2, 6, 16), (4, 4, 2, 0), (far, 0, 3, 1)]:
        ring = [(x, y), (x+w, y), (x+w, y+w), (x, y+w)]
        if reverse and flag == 16:
            ring.reverse()
        hatch.paths.add_polyline_path(ring, is_closed=True, flags=flag)
    drawing = tmp_path / "islands.dxf"
    doc.saveas(drawing)
    for command in ("measure", "loops"):
        code, result, err = _run_cli(command, str(drawing), "--layout", "Model", "--json")
        assert code == 0, err
        assert result["hatch_area"] == pytest.approx(expected, rel=1e-12)
    if far == 100:
        image = tmp_path / "islands.png"
        code, meta, err = _run_cli("render", str(drawing), "--layout", "Model", "--json",
                                   "--theme", "color", "--no-rotate", "--bbox", "-1,-1,11,11",
                                   "--max-px", "480", "-o", str(image))
        assert code == 0, err
        with Image.open(image) as img:
            rgb = img.convert("RGB")
            for x, filled in [(1, True), (3, style == 2), (5, style != 1)]:
                dx, dy = (x - a for a in meta["scene_anchor"])
                u, v = [round(anchor + a * dx + b * dy)
                        for anchor, (a, b) in zip(meta["pixel_anchor"], meta["pixel_basis"])]
                red, green, blue = rgb.getpixel((u, v))
                assert (red > max(green, blue) + 40) == filled, (style, reverse, x)


@pytest.mark.parametrize("style,area,rings", [(0, 48, 3), (1, 44, 2), (2, 80, 1)])
@pytest.mark.parametrize("scale", [1, 2])
def test_hatch_clipped_viewport_rings(tmp_path, style, area, rings, scale):
    from ezdxf.math import area as polygon_area
    doc = ezdxf.new("R2010", units=4)
    hatch = doc.modelspace().add_hatch(color=1)
    hatch.dxf.hatch_style = style
    for lo, hi, flag in [(0, 10, 1), (2, 8, 16), (4, 6, 0)]:
        hatch.paths.add_polyline_path([(lo, lo), (hi, lo), (hi, hi), (lo, hi)], flags=flag)
    vp = doc.layouts.get("Layout1").add_viewport(
        center=(20, 20), size=(8*scale, 12*scale), view_center_point=(5, 5), view_height=12)
    vp.dxf.id = vp.dxf.status = 2
    drawing = tmp_path / "rings.dxf"
    doc.saveas(drawing)

    def query(layout, *args):
        rc, result, err = _run_cli("query", str(drawing), "--layout", layout, "--no-rotate",
                                    "--json", *args)
        assert rc == 0 and result["ok"], (result, err)
        row, = result["entities"]
        return row

    plain = query("Model", "--type", "HATCH")
    assert not plain["points"] and "hatch_paths" not in plain
    model = query("Model", "--type", "HATCH", "--include-points")
    source = query("Model", "--source", hatch.dxf.handle)
    assert model["hatch_paths"] == source["hatch_paths"]
    assert model["hatch_paths"]["style"] == ("Normal", "Outer", "Ignore")[style]
    assert len(model["hatch_paths"]["ends"]) == 3
    assert model["hatch_paths"]["ends"][-1] == len(model["points"])
    assert source["projection"]["area_xy"] == pytest.approx((68, 64, 100)[style])
    assert source["projection"]["error_bound"] is None
    paper = query("Layout1", "--type", "HATCH", "--include-points")
    ends = paper["hatch_paths"]["ends"]
    assert len(ends) == rings and ends[-1] == len(paper["points"])
    assert paper["area"] == pytest.approx(area)
    areas = sorted((polygon_area(paper["points"][i:j]) / scale**2
                    for i, j in zip([0] + ends[:-1], ends)), reverse=True)
    assert areas == pytest.approx([80, 36, 4][:rings])


@pytest.mark.parametrize("inverted", [False, True])
def test_model_xclip_ring_and_open_strokes(tmp_path: Path, inverted: bool):
    from ezdxf.xclip import XClip

    doc = ezdxf.new("R2018")
    block = doc.blocks.new("RING")
    for radius in (3, 1):
        block.add_circle((0, 0), radius)
    block.add_line((-6, 3.5), (6, 3.5))
    parent = doc.blocks.new("PARENT")
    child = parent.add_blockref("RING", (0, 0))
    clip = XClip(child)
    clip.set_block_clipping_path([(0, -5), (8, -5), (8, 5), (0, 5)])
    if inverted:
        clip.invert_clipping_path(ignore_acad_compatibility=True)
    wrapper = doc.modelspace().add_blockref("PARENT", (10, 20), dxfattribs={"rotation": 90})
    XClip(wrapper).set_block_clipping_path([(-4, -4), (4, 4)])
    path = tmp_path / "half-ring.dxf"
    doc.saveas(path)
    for scale in (1, 2):
        rc, measured, err = _run_cli("measure", str(path), "--layout", "Model", "--json",
                                     "--scale", str(scale))
        assert rc == 0 and measured, err
        assert measured["total_linear_length"] == pytest.approx((8 * math.pi + 12) * scale)
        assert measured["total_net_area"] == pytest.approx(8 * math.pi * scale**2)
        visible = measured["xclip"]
        assert visible["total_linear_length"] == pytest.approx((4 * math.pi + 4) * scale, rel=2e-6)
        assert visible["total_net_area"] == pytest.approx(4 * math.pi * scale**2, rel=1e-5)
    rc, cropped, err = _run_cli("measure", str(path), "--layout", "Model", "--json",
                                "--bbox", "5,18,15,22", "--no-rotate")
    assert rc == 0 and cropped, err
    visible = cropped["xclip"]
    assert visible["total_linear_length"] == pytest.approx(
        math.pi + 6 * math.asin(2 / 3) + 2, rel=2e-6)
    # Only the smaller circle is contained in the selection. XCLIP retains half.
    assert cropped["total_net_area"] == pytest.approx(math.pi)
    assert visible["total_net_area"] == pytest.approx(math.pi / 2, rel=2e-6)


@pytest.mark.parametrize("limit", [2, 0.75])
def test_xclip_retraced_path_and_mixed_scopes(tmp_path: Path, limit: float):
    from ezdxf.xclip import XClip

    doc = ezdxf.new("R2018")
    block = doc.blocks.new("PART")
    block.add_lwpolyline([(-5, 0), (5, 0), (-5, 0), (5, 0)])
    block.add_circle((0, 2), 1)
    insert = doc.modelspace().add_blockref("PART", (0, 0))
    XClip(insert).set_block_clipping_path([(-limit, -4), (limit, 4)])
    doc.modelspace().add_circle((0, 2), 0.5)
    path = tmp_path / "mixed.dxf"
    doc.saveas(path)
    rc, result, err = _run_cli("measure", str(path), "--layout", "Model", "--json")
    assert rc == 0 and result, err
    assert result["total_linear_length"] == pytest.approx(30 + 3 * math.pi)
    visible = result["xclip"]
    assert visible["clipped_entities"] == 2
    if limit == 2:
        assert visible["total_linear_length"] == pytest.approx(12 + 3 * math.pi, rel=2e-6)
        assert visible["total_net_area"] == result["total_net_area"] == pytest.approx(0.75 * math.pi)
    else:
        assert visible["total_linear_length"] == pytest.approx(
            6 * limit + 4 * math.asin(limit) + math.pi, rel=2e-6)
        assert visible["total_net_area"] is None
        assert visible["area_unavailable_reason"] == "no_common_clip_chain"


@pytest.mark.parametrize("lo,hi", [
    (-1., 999999.5),
    (-1., 999999.),
    (999999.9999995, 1000001.),
])
def test_xclip_resolves_strips_below_component_tolerance(tmp_path: Path, lo, hi):
    from ezdxf.xclip import XClip

    doc = ezdxf.new("R2018", units=4)
    block = doc.blocks.new("PANEL")
    block.add_lwpolyline([(0, 0), (1e6, 0), (1e6, 1000), (0, 1000)], close=True)
    insert = doc.modelspace().add_blockref("PANEL", (0, 0))
    XClip(insert).set_block_clipping_path([(lo, -1), (hi, 1001)])
    drawing = tmp_path / "strip.dxf"
    doc.saveas(drawing)
    rc, result, err = _run_cli("measure", str(drawing), "--layout", "Model", "--json")
    assert rc == 0 and result, err
    assert result["total_net_area"] == 1e9
    expected = (min(hi, 1e6) - max(lo, 0.)) * 1000
    assert result["xclip"]["total_net_area"] == pytest.approx(expected, rel=1e-11, abs=1e-11)
    assert result["xclip"]["area_certainty"] == "exact"


@pytest.mark.parametrize("corner,removed", [
    ([(1e6, 999), (999999, 1000)], 0.5),
    ([(1e6-0.0005, 1000)], 0.25),
])
def test_xclip_preserves_small_cuts_inside_identical_bounds(tmp_path, corner, removed):
    from ezdxf.xclip import XClip

    doc = ezdxf.new("R2018", units=4)
    block = doc.blocks.new("PANEL")
    block.add_lwpolyline([(0, 0), (1e6, 0), (1e6, 1000), (0, 1000)], close=True)
    insert = doc.modelspace().add_blockref("PANEL", (0, 0))
    XClip(insert).set_block_clipping_path([(0, 0), (1e6, 0), *corner, (0, 1000)])
    drawing = tmp_path / "corner.dxf"
    doc.saveas(drawing)
    rc, result, err = _run_cli("measure", str(drawing), "--layout", "Model", "--json")
    assert rc == 0 and result, err
    assert result["total_net_area"] == 1e9
    assert result["xclip"]["total_net_area"] == pytest.approx(1e9 - removed, rel=0, abs=1e-5)


@pytest.mark.parametrize("offset,reverse", [(0, False), (1e8, True)])
def test_boolean_union_hole_and_island_preserve_input_boundaries(tmp_path, offset, reverse):
    from collections import Counter
    geo = pytest.importorskip("shapely", minversion="2")

    # Union of the first three shells is [0,14] x [0,10]. One repeated
    # shell, two overlapping holes, and a 1 x 1 island inside the first hole.
    bounds = [(0, 0, 10, 10), (8, 0, 12, 10), (12, 0, 14, 10),
              (0, 0, 10, 10), (1, 1, 5, 5), (3, 1, 7, 5), (2, 2, 3, 3)]
    shapes = [geo.box(offset+x, y-offset, offset+u, v-offset) for x, y, u, v in bounds]
    shell = geo.union_all(shapes[:4])
    hole = geo.union_all(shapes[4:6])
    expected = shell.difference(hole).union(shapes[-1])
    assert shell.area == 140 and hole.area == 24 and expected.area == 117
    assert len(expected.geoms) == 2 and sum(len(g.interiors) for g in expected.geoms) == 1
    doc = ezdxf.new("R2018", units=4)
    originals = {}
    for i in (reversed(range(len(shapes))) if reverse else range(len(shapes))):
        pts = list(shapes[i].exterior.coords)[:-1]
        if (i == 3) != reverse:
            pts.reverse()
        entity = doc.modelspace().add_lwpolyline(pts, close=True)
        originals[entity.dxf.handle] = pts
    drawing = tmp_path / "union.dxf"
    doc.saveas(drawing)

    def run(action, *args):
        rc, result, err = _run_cli(action, str(drawing), "--layout", "Model", "--json", *args)
        assert rc == 0 and result, err
        return result

    rows = run("query", "--type", "LWPOLYLINE", "--include-points", "--limit", "0")["entities"]
    assert Counter(r["handle_hex"] for r in rows) == Counter(originals.keys())
    for row in rows:
        assert [tuple(p) for p in row["points"][:4]] == originals[row["handle_hex"]]
    loops = run("loops", "--limit", "0")
    assert not loops["loops_incomplete"]
    assert loops["total_gross_area"] == shell.area
    assert loops["total_net_area"] == expected.area
    assert run("measure")["total_net_area"] == expected.area
    assert run("audit")["total_net_area_cad"] == expected.area
    # The reversed duplicate retains an input handle but is counted only once.
    actual = Counter(geo.normalize(geo.Polygon(row["vertices"])).wkb for row in loops["loops"])
    assert actual == Counter(geo.normalize(g).wkb for i, g in enumerate(shapes) if i != 3)


@pytest.mark.parametrize("spacing", [0, 3, 4, 8, 12])
@pytest.mark.parametrize("offset,inverted", [(0, False), (1_000_000, True)])
def test_xclip_multiple_inserts_keep_holes_and_union_once(tmp_path: Path, spacing: int, offset, inverted):
    from ezdxf.xclip import XClip
    box = pytest.importorskip("shapely", minversion="2").box
    from shapely.affinity import translate

    doc = ezdxf.new("R2018")
    part = doc.blocks.new("FRAME")
    for radius in (4, 1):
        part.add_lwpolyline([(-radius, -radius), (radius, -radius),
                             (radius, radius), (-radius, radius)], close=True)
    frame = box(-4, -4, 4, 4).difference(box(-1, -1, 1, 1))
    expected = None
    for x, lo, hi in [(0, -4, 2), (spacing, -2, 4)]:
        insert = doc.modelspace().add_blockref("FRAME", (offset + x, -offset))
        clip = XClip(insert)
        if inverted:
            # Remove the opposite side of the frame with an inverted mask.
            edge = (-6, lo) if lo > -4 else (hi, 6)
            clip.set_block_clipping_path([(edge[0], -5), (edge[1], -5),
                                          (edge[1], 5), (edge[0], 5)])
            clip.invert_clipping_path(ignore_acad_compatibility=True)
        else:
            clip.set_block_clipping_path([(lo, -5), (hi, 5)])
        cropped = translate(frame.intersection(box(lo, -5, hi, 5)), xoff=x)
        expected = cropped if expected is None else expected.union(cropped)
    path = tmp_path / "frames.dxf"
    doc.saveas(path)
    rc, measured, err = _run_cli("measure", str(path), "--layout", "Model", "--json")
    assert rc == 0 and measured, err
    visible = measured["xclip"]
    assert visible["clipped_entities"] == 4
    assert visible["total_linear_length"] == pytest.approx(56)
    assert visible["total_net_area"] == pytest.approx(expected.area)
    assert visible["area_scope_count"] == 2


def test_xclip_stitched_edges_must_share_mask(tmp_path: Path):
    from ezdxf.xclip import XClip

    doc = ezdxf.new("R2018")
    part = doc.blocks.new("OPEN")
    part.add_line((0, 0), (4, 0))
    part.add_line((4, 0), (4, 4))
    model = doc.modelspace()
    model.add_line((4, 4), (0, 4))
    model.add_line((0, 4), (0, 0))
    insert = model.add_blockref("OPEN", (0, 0))
    XClip(insert).set_block_clipping_path([(1, -1), (5, 5)])
    path = tmp_path / "mixed-edges.dxf"
    doc.saveas(path)
    rc, measured, err = _run_cli("measure", str(path), "--layout", "Model", "--json")
    assert rc == 0 and measured, err
    assert measured["total_net_area"] == pytest.approx(16)
    assert measured["xclip"]["total_linear_length"] == pytest.approx(15)
    assert measured["xclip"]["total_net_area"] is None
    assert measured["xclip"]["area_unavailable_reason"] == "mixed_clip_edges"


@pytest.mark.parametrize("version", ["AC1014", "AC1015", "AC1018"])
def test_xclip_public_circle_explains_model_area_delta(version):
    geo = pytest.importorskip("shapely", minversion="2")
    from shapely.affinity import affine_transform

    path = REPO_ROOT / "tests" / "fixtures" / "public_dwgs" / f"sample_{version}.dwg"
    if not path.is_file():
        pytest.skip("public DWG sample unavailable")

    def call(action, *args):
        rc, data, err = _run_cli(action, str(path), "--layout", "Model", "--json", *args)
        assert rc == 0 and data, err
        return data

    rows = call("query", "--source", "A0F")["entities"]
    row, = [r for r in rows if r["insert_handle_path"] == ["D2F"]]
    source = row["source_ref"]
    evidence = call("query", "--source", source)
    clip, = evidence["xclips"]
    assert not clip["inverted"]
    native = row["native"]
    circle = native["geometry"]
    assert circle["normal"] == [0, 0, 1]
    assert circle["angles"] == pytest.approx([0, math.tau])
    m = native["placement"]
    assert circle["center"][2] == 0
    disk = geo.Point(circle["center"][:2]).buffer(circle["radius"], quad_segs=16384)
    disk = affine_transform(disk, [m[0], m[1], m[4], m[5], m[3], m[7]])
    mask = geo.Polygon(clip["boundary_xy"])
    projected = call("measure", "--source", source)["xclip"]
    assert projected["length_xy"] == pytest.approx(disk.boundary.intersection(mask).length, abs=1e-6)
    assert projected["enclosed_area_xy"] == pytest.approx(disk.intersection(mask).area, abs=1e-6)
    model = call("measure")
    assert model["xclip"]["clipped_entities"] == 1
    assert model["xclip"]["area_certainty"] == "approximate"
    removed = model["total_net_area"] - model["xclip"]["total_net_area"]
    assert removed == pytest.approx(disk.difference(mask).area, abs=4e-6)


@pytest.mark.parametrize("nested", [False, True])
@pytest.mark.parametrize("inverted", [False, True])
def test_xclip_rotated_array_keeps_every_visible_cell(tmp_path: Path, nested: bool, inverted: bool):
    from ezdxf.xclip import XClip

    path = tmp_path / "array.dxf"
    doc = ezdxf.new("R2018")
    block = doc.blocks.new("MARKER", base_point=(2, 3))
    block.add_text("INNER", dxfattribs={"insert": (3, 4), "height": 0.1})
    block.add_text("OUTER", dxfattribs={"insert": (7 if inverted else 6.0000001, 4), "height": 0.1})
    block.add_circle((3, 4), 0.5, dxfattribs={"color": 1})
    block.add_circle((7, 4), 0.75, dxfattribs={"color": 3})
    parent = doc.modelspace()
    if nested:
        parent = doc.blocks.new("WRAPPER")
        doc.modelspace().add_blockref("WRAPPER", (200, 300), dxfattribs={"rotation": 90})
    ins = parent.add_blockref("MARKER", (10, 20), dxfattribs={"rotation": 90})
    ins.grid((2, 3), (15, 20))
    clip = XClip(ins)
    clip.set_block_clipping_path([(2, 3), (6, 3), (6, 7), (2, 7)])
    if inverted:
        # Synthetic roundtrip record only. This export is not a native DWG reference.
        clip.invert_clipping_path(ignore_acad_compatibility=True)
    doc.saveas(path)

    def call(action, *args):
        rc, payload, err = _run_cli(action, str(path), "--layout", "Model", "--json", *args)
        assert rc == 0 and payload, err
        return payload

    label, radius, shift = ("OUTER", 0.75, 4) if inverted else ("INNER", 0.5, 0)
    expected = sorted((x, y + shift) for x in (-6, 9) for y in (21, 41, 61))
    if nested:
        expected = sorted((200 - y, 300 + x) for x, y in expected)
    query = call("query", "--type", "ANY_TEXT", "--include-points", "--limit", "0")
    rows = query["entities"]
    assert [t["text"] for t in rows] == [label] * 6
    assert len({tuple(t["insert_handle_path"]) for t in rows}) == 6
    assert sorted(tuple(round(v, 8) for v in t["points"][0]) for t in rows) == expected
    inspect = call("inspect", "--full")["inspect"]
    assert [t["text"] for t in inspect["texts"]] == [label] * 6
    assert sorted((round(t["x"], 8), round(t["y"], 8)) for t in inspect["texts"]) == expected

    loops = call("measure", "--loops", "--limit", "0")
    assert loops["total"] == 6
    area = pytest.approx(6 * math.pi * radius**2)
    assert loops["total_net_area"] == area
    assert call("audit")["total_net_area_cad"] == area
    assert sorted(tuple(round(v, 8) for v in r["centroid"]) for r in loops["loops"]) == expected
    image = tmp_path / "array.png"
    rendered = call("render", "-o", str(image), "--max-px", "900", "--theme", "color")
    xmin, ymin, xmax, ymax = rendered["bbox"]
    assert all(xmin <= x <= xmax and ymin <= y <= ymax for x, y in expected)
    def check_colors(rgb):
        # Each cell must show exactly the selected side's color.
        cols, rows = ((3, 2) if nested else (2, 3))
        for col in range(cols):
            for row in range(rows):
                tile = rgb.crop((rgb.width * col // cols, rgb.height * row // rows,
                                 rgb.width * (col + 1) // cols, rgb.height * (row + 1) // rows))
                colors = tile.getcolors(tile.width * tile.height)
                assert any(r > 150 and r - g > 40 for _, (r, g, _) in colors) == (not inverted)
                assert any(g > 150 and g - r > 40 for _, (r, g, _) in colors) == inverted

    with Image.open(image) as png:
        check_colors(png.convert("RGB"))
    pdf = tmp_path / "array.pdf"
    page = call("render", "-o", str(pdf), "--theme", "color")["pages"][0]
    assert page["bbox"] == pytest.approx(rendered["bbox"])
    # Hidden strokes can still occur in the PDF stream. Compare visible pixels.
    if importlib.util.find_spec("pymupdf"):
        import pymupdf
        with pymupdf.open(pdf) as document:
            pix = document[0].get_pixmap(alpha=False)
            check_colors(Image.frombytes("RGB", (pix.width, pix.height), pix.samples))


@pytest.mark.parametrize("rectangle", [False, True])
@pytest.mark.parametrize("stale", [False, True])
def test_xclip_saved_inner_path_is_independent_of_bridge(tmp_path: Path, rectangle, stale):
    from ezdxf.math import Vec2
    from ezdxf.xclip import XClip

    doc = ezdxf.new("R2018")
    block = doc.blocks.new("TEST")
    for x, y, label, radius in [(1, 1, "HIDDEN", 0.25), (7, 2, "KEPT", 0.5)]:
        block.add_text(label, dxfattribs={"insert": (x, y), "height": 0.1})
        block.add_circle((x, y), radius)
    ins = doc.modelspace().add_blockref("TEST", (10, 20))
    clip = XClip(ins)
    # The saved rectangle has just two diagonal corners. The concave path
    # shares only the bridge anchor with the main filter.
    inner = [(0, 0), (4, 4)] if rectangle else [
        (0, 0), (9, 0), (9, 1), (4, 1), (4, 3), (9, 3), (9, 4), (0, 4),
    ]
    bridge = [(0, 0), (-1, 0), (-1, 6), (10, 6), (10, -1), (-1, -1),
              (-1, -0.01), (0, -0.01)]
    clip.set_block_clipping_path(bridge)
    saved = list(bridge)
    if stale:
        saved[2] = (-2, 6)
    clip._set_inverted_clipping_path(Vec2.list(inner), Vec2.list(saved))
    path = tmp_path / "bridge.dxf"
    doc.saveas(path)

    def call(action, *args):
        rc, payload, err = _run_cli(action, str(path), "--layout", "Model", "--json", *args)
        assert rc == 0 and payload, err
        return payload

    labels = sorted(row["text"] for row in call("query", "--type", "ANY_TEXT")["entities"])
    assert labels == (["HIDDEN", "KEPT"] if stale else ["KEPT"])
    assert sorted(t["text"] for t in call("inspect", "--full")["inspect"]["texts"]) == labels
    expected = math.pi * (0.5**2 + (0.25**2 if stale else 0))
    measured = call("measure", "--loops")
    assert measured["total"] == len(labels)
    assert measured["total_net_area"] == pytest.approx(expected)
    assert call("audit")["total_net_area_cad"] == pytest.approx(expected)


@pytest.mark.parametrize("inverted", [False, True])
@pytest.mark.parametrize("offset,rotation,scale", [(0, 0, 1), (1_000_000, 37, -2)])
def test_unflagged_spline_xclip_matches_source_and_model(tmp_path, inverted, offset, rotation, scale):
    from ezdxf.xclip import XClip

    doc = ezdxf.new("R2018")
    doc.header["$INSUNITS"] = 4
    block = doc.blocks.new("CLIPPED")
    sp = block.add_open_spline([(0, 0), (3, 0), (3, 4), (0, 4), (0, 0)], degree=1)
    insert = doc.modelspace().add_blockref("CLIPPED", (offset, -offset), dxfattribs={
        "rotation": rotation, "xscale": scale, "yscale": abs(scale)})
    clip = XClip(insert)
    clip.set_block_clipping_path([(-1, -1), (1, -1), (1, 5), (-1, 5)])
    if inverted:
        clip.invert_clipping_path(ignore_acad_compatibility=True)
    path = tmp_path / "spline-clip.dxf"
    doc.saveas(path)

    def call(action, *args):
        rc, data, err = _run_cli(action, str(path), "--layout", "Model", "--json", *args)
        assert rc == 0 and data, err
        return data

    row, = call("query", "--source", sp.dxf.handle)["entities"]
    assert row["native"]["geometry"]["data"]["closed"] is False
    assert row["area_closure"] == "clamped_spline_simple_xy_ring"
    source = call("measure", "--source", row["source_ref"])
    model = call("measure")
    assert source["length_3d"] == pytest.approx(14 * abs(scale))
    assert model["total_net_area"] == pytest.approx(12 * scale**2)
    # Only three original sides contribute. The new cut is not a source stroke.
    width = 2 if inverted else 1
    area = pytest.approx(4 * width * scale**2)
    length = pytest.approx((4 + 2 * width) * abs(scale))
    assert source["xclip"]["enclosed_area_xy"] == area
    assert source["xclip"]["length_xy"] == length
    assert model["xclip"]["total_net_area"] == area
    assert model["xclip"]["total_linear_length"] == length


def test_unflagged_clamped_spline_area_preserves_instance_and_raw_flag(tmp_path: Path) -> None:
    path = tmp_path / "returning.dxf"
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4
    block = doc.blocks.new("RETURN")
    spline = block.add_open_spline([(0, 0), (3, 0), (3, 4), (0, 4), (0, 0)], degree=1)
    for x, scale in [(0, 1), (100, -2)]:
        doc.modelspace().add_blockref("RETURN", (x, 0), dxfattribs={
            "rotation": 37, "xscale": scale, "yscale": abs(scale)})
    doc.saveas(path)

    def call(action, *args):
        rc, data, err = _run_cli(action, str(path), "--layout", "Model", "--json", *args)
        assert rc == 0 and data, err
        return data

    rows = call("query", "--type", "SPLINE", "--include-points")["entities"]
    assert len(rows) == 2
    assert all(not r["closed"] and r["points"][0] == r["points"][-1] for r in rows)
    sources = call("query", "--source", spline.dxf.handle)["entities"]
    assert len({r["source_ref"] for r in sources}) == 2
    lengths = []
    for source in sources:
        assert source["native"]["geometry"]["data"]["closed"] is False
        assert source["area_closure"] == "clamped_spline_simple_xy_ring"
        measured = call("measure", "--source", source["source_ref"])
        assert measured["entity"]["insert_handle_path"] == source["insert_handle_path"]
        assert measured["spline"]["closing_chord_3d"] == 0
        lengths.append(measured["length_3d"])
    assert sorted(lengths) == pytest.approx([14, 28])
    loops = call("measure", "--loops", "--limit", "0")
    assert [r["source"] for r in loops["loops"]] == ["spline", "spline"]
    assert sorted(r["area"] for r in loops["loops"]) == pytest.approx([12, 48])
    assert loops["total_net_area"] == pytest.approx(60)
    assert call("measure")["total_net_area"] == pytest.approx(60)
    assert call("audit")["total_net_area_cad"] == pytest.approx(60)


def test_discontinuous_spline_exact_length_and_render_both_branches_no_bridge(tmp_path: Path) -> None:
    dxf = tmp_path / "disc_spline.dxf"
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4
    msp = doc.modelspace()
    # Degree-1 spline with full-multiplicity interior knot (multiplicity = degree + 1 = 2 at u=0.5):
    # Branch 1: (0, 0) -> (50, 0) (len=50), jump to Branch 2: (150, 0) -> (200, 0) (len=50).
    # Total exact length = 100.0 (gap [50..150] must NOT be counted or drawn).
    msp.add_open_spline(
        control_points=[(0.0, 0.0, 0.0), (50.0, 0.0, 0.0), (150.0, 0.0, 0.0), (200.0, 0.0, 0.0)],
        degree=1,
        knots=[0.0, 0.0, 0.5, 0.5, 1.0, 1.0],
        dxfattribs={"color": 1},
    )
    # Add reference corner ticks so render bbox spans [0..200] x [-20..20] cleanly
    msp.add_line((0.0, -20.0), (0.0, -19.0), dxfattribs={"color": 7})
    msp.add_line((200.0, 19.0), (200.0, 20.0), dxfattribs={"color": 7})
    doc.saveas(str(dxf))

    # 1. Analytic linear length = 100 (spline) + 2 (ticks) = 102
    rc, jm, err = _run_cli("measure", str(dxf), "--json")
    assert rc == 0, err
    assert jm is not None
    assert jm["total_linear_length"] == pytest.approx(102.0, rel=1e-6)

    # 2. Raster PNG render must draw BOTH branches (x=25 and x=175) and leave gap (x=100) blank
    out_png = tmp_path / "disc_spline.png"
    rc, jr, err = _run_cli(
        "render", str(dxf), "-o", str(out_png), "--theme", "color", "--max-px", "800", "--json"
    )
    assert rc == 0, err
    assert jr is not None and jr["drawn_primitives"] == 4
    assert out_png.is_file()
    im = Image.open(out_png).convert("RGB")
    w, h = im.size
    # Sample horizontal band around midline y = h // 2 (anti-aliased red stroke on white bg)
    def _has_red_ink(x_frac: float) -> bool:
        cx = int(w * x_frac)
        for dx in range(-12, 13):
            for dy in range(-12, 13):
                px = max(0, min(w - 1, cx + dx))
                py = max(0, min(h - 1, h // 2 + dy))
                r, g, b = im.getpixel((px, py))
                if r >= 180 and (r - g) >= 40 and (r - b) >= 40:
                    return True
        return False

    assert _has_red_ink(0.22), "Left branch of discontinuous spline disappeared in PNG render!"
    assert _has_red_ink(0.78), "Right branch of discontinuous spline disappeared in PNG render!"
    assert not _has_red_ink(0.50), "Spurious bridge line drawn across spline discontinuity gap!"

    # 3. Vector PDF export succeeds with >= 2 spline strokes
    out_pdf = tmp_path / "disc_spline.pdf"
    rc, jp, err = _run_cli("render", str(dxf), "-o", str(out_pdf), "--json")
    assert rc == 0, err
    assert out_pdf.is_file() and out_pdf.stat().st_size > 500
    assert jp is not None and jp["pages"][0]["drawn_primitives"] >= 4


def test_cross_layer_curved_holes_and_islands_analytic_parity(tmp_path: Path) -> None:
    dxf = tmp_path / "cross_layer_rings.dxf"
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4
    doc.layers.add("LAY_OUTER")
    doc.layers.add("LAY_HOLE")
    msp = doc.modelspace()
    # 4-level alternating concentric circles across 2 layers:
    # R=100 (solid) - R=60 (hole) + R=30 (island) - R=10 (hole)
    msp.add_circle((0, 0), 100.0, dxfattribs={"layer": "LAY_OUTER"})
    msp.add_circle((0, 0), 60.0, dxfattribs={"layer": "LAY_HOLE"})
    msp.add_circle((0, 0), 30.0, dxfattribs={"layer": "LAY_OUTER"})
    msp.add_circle((0, 0), 10.0, dxfattribs={"layer": "LAY_HOLE"})
    doc.saveas(str(dxf))

    expected_net = math.pi * (100.0**2 - 60.0**2 + 30.0**2 - 10.0**2)
    rc_m, jm, err_m = _run_cli("measure", str(dxf), "--json")
    rc_l, jl, err_l = _run_cli("measure", str(dxf), "--loops", "--json")
    rc_a, ja, err_a = _run_cli("audit", str(dxf), "--json")
    assert rc_m == 0 and rc_l == 0 and rc_a == 0, (err_m, err_l, err_a)
    assert jm["total_net_area"] == pytest.approx(expected_net, rel=1e-6)
    assert jl["total_net_area"] == pytest.approx(expected_net, rel=1e-6)
    assert ja["total_net_area_cad"] == pytest.approx(expected_net, rel=1e-6)


@pytest.mark.parametrize("angle", [0., 30.])
@pytest.mark.parametrize("offset,half_height", [(0., 10.), (0., 11.), (10., 10.)])
def test_rotated_insert_ellipse_against_stitched_frame(tmp_path: Path, angle, offset, half_height):
    doc = ezdxf.new("R2010")
    doc.layers.add("FRAME")
    doc.layers.add("CUT")
    block = doc.blocks.new("PART")
    block.add_ellipse((-20, offset), major_axis=(0, 10), ratio=0.5, dxfattribs={"layer": "CUT"})
    model = doc.modelspace()
    insert = model.add_blockref("PART", (0, 100), dxfattribs={"rotation": angle})
    pose = insert.matrix44()
    corners = [pose.transform((x, y, 0)) for x, y in [
        (-130, half_height), (80, half_height), (80, -half_height), (-130, -half_height),
    ]]
    for a, b in zip(corners, corners[1:] + corners[:1]):
        model.add_line(a, b, dxfattribs={"layer": "FRAME"})
    path = tmp_path / "ellipse_frame.dxf"
    doc.saveas(path)

    # A contained ellipse is a hole. When its center lies on the edge,
    # exactly half of the ellipse extends the union outside the frame.
    frame = 210 * 2 * half_height
    ellipse = 50 * math.pi
    expected = frame + ellipse / 2 if offset else frame - ellipse
    for action, flags, key in [
        ("measure", [], "total_net_area"),
        ("measure", ["--loops"], "total_net_area"),
        ("audit", [], "total_net_area_cad"),
    ]:
        rc, data, err = _run_cli(action, str(path), *flags, "--json")
        assert rc == 0 and data, err
        assert data[key] == pytest.approx(expected, rel=1e-6)
        if action == "measure" and not flags:
            layers = {row["layer"]: row["closed_area"] for row in data["by_layer"]}
            assert layers["FRAME"] == pytest.approx(frame, rel=1e-6)
            assert layers["CUT"] == pytest.approx(ellipse, rel=1e-6)


@pytest.mark.parametrize("scale", [1., 10.])
@pytest.mark.parametrize("gap,stitched", [(0., True), (1.5e-5, True), (0.01, False)])
def test_elliptic_slot_endpoint_evidence(tmp_path: Path, scale, gap, stitched, monkeypatch):
    """A drafting-tolerance closure and a strictly closed DXF are different evidence."""
    pytest.importorskip("shapely", minversion="2")
    import t5_oracle

    doc = ezdxf.new("R2010", units=0)
    model = doc.modelspace()
    frame = [(x * scale, y * scale) for x, y in [(-40, -20), (40, -20), (40, 20), (-40, 20)]]
    for a, b in zip(frame, frame[1:] + frame[:1]):
        model.add_line(a, b)
    for x, start, end in [(-15., 0.5, 1.5), (15., 1.5, 0.5)]:
        model.add_ellipse((x * scale, 0), major_axis=(10 * scale, 0), ratio=0.5,
                          start_param=start * math.pi, end_param=end * math.pi)
    model.add_line((-15 * scale, 5 * scale), (15 * scale, 5 * scale))
    model.add_line(((-15 + gap) * scale, -5 * scale), (15 * scale, -5 * scale))
    path = tmp_path / "slot.dxf"
    doc.saveas(path)
    ref = t5_oracle.net_reference(ezdxf.readfile(path), drawing=path)
    outer = 3200 * scale**2
    hole = (300 + 50 * math.pi) * scale**2
    assert ref["net"] == pytest.approx(outer - (hole if gap == 0 else 0), rel=1e-6)
    assert [s["rings"] for s in ref["samples"]] == [2 if gap == 0 else 1] * 4
    trace = tmp_path / "audit.jsonl"
    monkeypatch.setenv("CADPEEK_TRACE_JSONL", str(trace))
    rc, loops, err = _run_cli("measure", str(path), "--loops", "--json")
    assert rc == 0 and loops, err
    rc, audit, err = _run_cli("audit", str(path), "--json")
    assert rc == 0 and audit, err
    assert loops["units"]["insunits_code"] == 0
    assert loops["total"] == audit["closed_loops_count"] == (2 if stitched else 1)
    assert loops["total_net_area"] == audit["total_net_area_cad"]
    assert loops["total_net_area"] == pytest.approx(outer - (hole if stitched else 0), rel=1e-6)
    events = [json.loads(line) for line in trace.read_text().splitlines()]
    moved = [e["data"] for e in events if e["node"] == "topo.moved_face"]
    assert bool(moved) == bool(gap and stitched)
    rc, summary, err = _run_cli("measure", str(path), "--json")
    assert rc == 0 and summary, err
    affected = [row for row in loops["loops"] if "endpoint_cluster" in row]
    for output in (loops, summary, audit):
        assert output["clustered_loop_count"] == len(affected) == int(bool(gap and stitched))
    if gap and stitched:
        evidence = affected[0]["endpoint_cluster"]
        assert affected[0]["measurement"]["error_bound_unavailable_reason"] == "endpoint_movement"
        assert affected[0]["id"] == 2 and evidence["duplicate_moved_edges"] == 0
        assert evidence["moved_edges"] == moved[0]["moved_edges"]
        sample = evidence["sample"]
        assert sample["source_ref"].startswith(sample["handle_hex"] + ".")
        rc, query, err = _run_cli("query", str(path), "--source", sample["handle_hex"], "--json")
        assert rc == 0 and query, err
        entity, = query["entities"]
        assert 0 <= sample["chord"]
        assert all(entity[k] == v for k, v in sample.items() if k != "chord")
        rc, page, err = _run_cli("measure", str(path), "--loops", "--limit", "1", "--json")
        assert rc == 0 and page, err
        assert page["clustered_loop_count"] == 1 and page["truncated"]
        assert "endpoint_cluster" not in page["loops"][0]
        edges = [e["data"] for e in events if e["node"] == "topo.moved_edge"]
        assert edges and all(e["max_shift"] > e["roundoff"] > 0 for e in edges)
        assert all(e["curved"] and 0 < e["moved_edges"] <= e["edges"] for e in moved)
        assert loops["area_certainty"] == audit["area_certainty"] == "approximate"


@pytest.mark.parametrize("layout", ["Model", "Layout1"])
def test_cluster_source_on_repeated_insert(tmp_path: Path, layout):
    doc = ezdxf.new("R2010", units=4)
    block = doc.blocks.new("SLOT")
    for x, start, end in [(-15., 0.5, 1.5), (15., 1.5, 0.5)]:
        block.add_ellipse((x, 0), major_axis=(10, 0), ratio=0.5,
                          start_param=start * math.pi, end_param=end * math.pi)
    block.add_line((-15., 5.), (15., 5.))
    block.add_line((-15. + 1.5e-5, -5.), (15., -5.))
    space = doc.layouts.get(layout)
    space.add_line((0, 0), (1, 1), dxfattribs={"layer": "IGNORE"})
    instances = [space.add_blockref("SLOT", (x, 20)) for x in (30., 90.)]
    path = tmp_path / "instances.dxf"
    doc.saveas(path)
    rc, result, err = _run_cli("measure", str(path), "--layout", layout, "--loops",
                               "--layer", "0", "--json")
    assert rc == 0 and result, err
    assert result["clustered_loop_count"] == result["total"] == 2
    for ring, instance in zip(sorted(result["loops"], key=lambda r: r["bbox"][0]), instances, strict=True):
        sample = ring["endpoint_cluster"]["sample"]
        assert sample["insert_handle_path"] == [instance.dxf.handle]
        assert sample["handle_hex"] in {e.dxf.handle for e in block}
        rc, query, err = _run_cli("query", str(path), "--layout", layout, "--source", sample["handle_hex"], "--json")
        assert rc == 0 and query, err
        match, = [e for e in query["entities"] if all(
            e[k] == v for k, v in sample.items() if k != "chord")]
        assert sample["source_ref"] == match["source_ref"]
        rc, found, err = _run_cli("query", str(path), "--layout", layout, "--source", sample["source_ref"], "--json")
        assert rc == 0 and found["entity"] == match, err
        assert found["entity"]["native_status"] == "captured"
        assert found["entity"]["space"] == layout


def test_mirrored_scaled_insert_curved_jacobian_parity(tmp_path: Path) -> None:
    dxf = tmp_path / "mirrored_block.dxf"
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4
    blk = doc.blocks.new("CURVED_PART")
    # Stadium slot: 40x20 rect + 2 semicircles r=10 => area = 800 + 100*pi
    blk.add_lwpolyline(
        [(0, 0, 0, 0, 0), (40, 0, 0, 0, 1.0), (40, 20, 0, 0, 0), (0, 20, 0, 0, 1.0)],
        format="xyseb",
        close=True,
    )
    # Circular hole r=5 => area = 25*pi
    blk.add_circle((20, 10), 5.0)
    # Net block area = 800 + 75*pi

    msp = doc.modelspace()
    # Mirrored 1:1 copy (sx=-1, sy=1) -> Jacobian |det| = 1
    msp.add_blockref("CURVED_PART", (0, 0), dxfattribs={"xscale": -1.0, "yscale": 1.0})
    # Mirrored non-uniformly scaled copy (sx=-2, sy=3) at disjoint location -> Jacobian |det| = 6
    msp.add_blockref("CURVED_PART", (500, 0), dxfattribs={"xscale": -2.0, "yscale": 3.0})
    doc.saveas(str(dxf))

    block_net = 800.0 + 75.0 * math.pi
    expected_net = (1.0 + 6.0) * block_net
    rc_m, jm, err_m = _run_cli("measure", str(dxf), "--json")
    rc_l, jl, err_l = _run_cli("measure", str(dxf), "--loops", "--json")
    assert rc_m == 0 and rc_l == 0, (err_m, err_l)
    assert jm["total_net_area"] == pytest.approx(expected_net, rel=1e-3)
    assert jl["total_net_area"] == pytest.approx(expected_net, rel=1e-3)


def test_non_rectangular_concave_l_shaped_viewport_clip_analytic(tmp_path: Path) -> None:
    dxf = tmp_path / "l_viewport.dxf"
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 6  # Meters
    msp = doc.modelspace()
    psp = doc.layout("Layout1")
    psp.page_setup(size=(841, 594), margins=(0, 0, 0, 0), units="mm")

    # 20x20 m solid room [0..20] x [0..20]
    msp.add_lwpolyline([(0, 0), (20, 0), (20, 20), (0, 20)], close=True)

    # L-shaped clip boundary in PaperSpace centered at (200, 200) at 1:100 (lambda=10 mm/m):
    # Full 200x200 mm square [100..300] x [100..300] minus top-right 100x100 mm quadrant [200..300] x [200..300]
    # => 3/4 of 20x20 m = 300 m^2!
    clip_l = psp.add_lwpolyline(
        [(100, 100), (300, 100), (300, 200), (200, 200), (200, 300), (100, 300)],
        close=True,
    )
    vp = psp.add_viewport(center=(200, 200), size=(200, 200), view_center_point=(10, 10), view_height=20.0)
    vp.dxf.status = 2
    vp.dxf.clipping_boundary_handle = clip_l.dxf.handle
    vp.dxf.flags = int(vp.dxf.get("flags", 0)) | 0x10000
    doc.saveas(str(dxf))

    rc, jm, err = _run_cli("measure", str(dxf), "--layout", "Layout1", "--json")
    assert rc == 0, err
    assert jm is not None
    assert jm["viewports"][0]["model"]["total_net_area"] == pytest.approx(300.0, rel=1e-5)
    assert jm["model_visible_union"]["total_net_area"] == pytest.approx(300.0, rel=1e-5)


def test_text_pagination_snapshot_version_detects_mid_pagination_edits(tmp_path: Path) -> None:
    dxf = tmp_path / "paged_texts.dxf"
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    for i in range(6):
        msp.add_text(f"ITEM_{i:02d}", dxfattribs={"insert": (10.0, 100.0 - i * 10.0), "height": 4.0})
    doc.saveas(str(dxf))

    # Page 1: capture snapshot_version
    rc0, p0, err0 = _run_cli(
        "query", str(dxf), "--type", "ANY_TEXT", "--offset", "0", "--limit", "2", "--json"
    )
    assert rc0 == 0, err0
    assert p0 is not None and p0["truncated"] is True and p0["next_offset"] == 2
    snap = p0.get("snapshot_version")
    assert isinstance(snap, str) and "-" in snap

    # Page 2 with matching snapshot_version succeeds
    rc1, p1, err1 = _run_cli(
        "query", str(dxf), "--type", "ANY_TEXT", "--offset", "2", "--limit", "2",
        "--snapshot-version", snap, "--json",
    )
    assert rc1 == 0, err1
    assert p1 is not None and p1["snapshot_version"] == snap
    assert [e["text"] for e in p1["entities"]] == ["ITEM_02", "ITEM_03"]

    # Equal-length in-place edit WITH RESTORED MTIME between page 2 and page 3!
    orig_stat = dxf.stat()
    raw = dxf.read_bytes()
    assert b"ITEM_05" in raw
    dxf.write_bytes(raw.replace(b"ITEM_05", b"ITEM_99", 1))
    os.utime(dxf, ns=(orig_stat.st_atime_ns, orig_stat.st_mtime_ns))

    # CLI page 3 with old snapshot_version MUST fail with INPUT_CHANGED
    rc2, p2, _ = _run_cli(
        "query", str(dxf), "--type", "ANY_TEXT", "--offset", "4", "--limit", "2",
        "--snapshot-version", snap, "--json",
    )
    assert rc2 != 0
    assert p2 is not None and p2.get("error_code") == "INPUT_CHANGED", p2


def test_bottom_left_text_anchor_inspect_and_query_order_parity(tmp_path: Path) -> None:
    """Regression: Left+Bottom TEXT with distinct insert/align Y must sort identically in inspect and query."""
    dxf = tmp_path / "bottom_left_order.dxf"
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    # Left+Bottom text whose insertion_point.y (0.09) differs from alignment_point.y (0.0)
    msp.add_text(
        "BOTTOM_LEFT_HIGH",
        dxfattribs={
            "insert": (50.0, 0.09),
            "align_point": (50.0, 0.0),
            "halign": 0,  # Left
            "valign": 1,  # Bottom
            "height": 0.2,
        },
    )
    msp.add_text(
        "BOTTOM_CENTER_ZERO",
        dxfattribs={
            "insert": (5.0, 0.0),
            "align_point": (5.0, 0.0),
            "halign": 1,  # Center
            "valign": 1,  # Bottom
            "height": 0.2,
        },
    )
    doc.saveas(str(dxf))

    rc_i, ji_raw, err_i = _run_cli("inspect", str(dxf), "--json")
    assert rc_i == 0, err_i
    ji = ji_raw.get("inspect", ji_raw)
    rc_q, jq, err_q = _run_cli("query", str(dxf), "--type", "ANY_TEXT", "--offset", "0", "--limit", "10", "--json")
    assert rc_q == 0, err_q
    insp_order = [(t.get("handle"), t.get("text")) for t in ji["texts"]]
    query_order = [(e.get("handle_hex"), e.get("text")) for e in jq["entities"]]
    assert insp_order == query_order
    assert [t for _, t in insp_order] == ["BOTTOM_LEFT_HIGH", "BOTTOM_CENTER_ZERO"]


@pytest.mark.parametrize("ratio", [1., .5])
@pytest.mark.parametrize("sign", [-1, 1])
@pytest.mark.parametrize("scale", [.01, 1., 1000.])
@pytest.mark.parametrize("gap", [-.0003, 0., .0003])
@pytest.mark.parametrize("indexed", [False, True])
def test_conic_containment_between_samples(tmp_path, ratio, sign, scale, gap, indexed):
    doc = ezdxf.new("R2010", units=4)
    space = doc.modelspace()
    r = 10 * scale
    if ratio == 1:
        space.add_circle((0, 0), r)
    else:
        space.add_ellipse((0, 0), major_axis=(r, 0), ratio=ratio)
    # Put the support point halfway between adjacent display vertices.
    theta = math.atan2(math.sin(math.pi/64), ratio * math.cos(math.pi/64))
    c, s = math.cos(theta), math.sin(theta)
    extent = r * math.hypot(c, ratio*s)
    right = extent * (1 + gap)
    corners = [(-2*r, -2*r), (right, -2*r), (right, 2*r), (-2*r, 2*r)]
    if indexed:
        # Add a remote serrated edge to exercise the concave R-tree path.
        corners.extend((-2*r + (i % 2)*r/8, 2*r - i*r/4) for i in range(1, 16))
    space.add_lwpolyline([(x*c-y*s, x*s+y*c) for x, y in corners[::sign]], close=True)
    path = tmp_path / "conic_support.dxf"
    doc.saveas(path)
    frame = (right + 2*r)*4*r - (r*r/4 if indexed else 0.)
    if gap >= 0:
        area = frame - math.pi*r*r*ratio
    else:
        t = 1 + gap
        area = frame + r*r*ratio*(math.acos(t) - t*math.sqrt(1-t*t))
    for action in ("measure", "loops", "audit"):
        rc, data, err = _run_cli(action, str(path), "--layout", "Model", "--no-rotate", "--json")
        assert rc == 0 and data, err
        suffix = "_cad" if action == "audit" else ""
        assert data["total_net_area" + suffix] == pytest.approx(area, rel=1e-6)
        assert data["total_gross_area" + suffix] == pytest.approx(max(area, frame), rel=1e-6)
