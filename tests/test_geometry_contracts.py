"""Independent geometric oracles; agreement between API surfaces is not the oracle."""
import json
import math
import subprocess

import common
import pytest

ezdxf = pytest.importorskip("ezdxf")


def cli(*args, request=None):
    return json.loads(subprocess.check_output(
        [common.cad_bin(), *args, "--json"], text=True, timeout=30,
        input=json.dumps(request) if request is not None else None,
    ))


def test_edit_keeps_extension_references_live(tmp_path):
    doc = ezdxf.new("R2013", units=4)
    target = doc.modelspace().add_line((1, 2), (3, 4))
    handle = target.dxf.handle
    doc.styles.new("LAB", dxfattribs={"font": "label.ttf", "width": .7})
    block = doc.blocks.new("DETAIL", base_point=(2, 4))
    note = block.add_text("TEST", dxfattribs={"style": "LAB"})
    doc.modelspace().add_blockref("DETAIL", (5, 3))
    doc.appids.add("APP")
    note.set_xdata("APP", [(1000, "untouched")])
    record = note.new_extension_dict().add_xrecord("CROSS")
    record.extend([(1, "KEEP"), (340, handle)])
    src, moved, deleted = (tmp_path / name for name in ("src.dxf", "moved.dxf", "deleted.dxf"))
    doc.saveas(src)
    original = src.read_bytes()
    action = {"op": "move", "handle_hex": handle, "etype": "LINE", "delta": [2, 3]}
    spec = {"snapshot_version": cli("query", src)["snapshot_version"], "operations": [action]}
    assert cli("annotate", src, "--edit", "-", "-o", moved, request=spec)["readback_verified"]
    saved = ezdxf.readfile(moved)
    assert saved.entitydb[handle].dxf.start == (3, 5, 0)
    assert saved.blocks["DETAIL"].block.dxf.base_point == (2, 4, 0)
    other = saved.entitydb[note.dxf.handle]
    assert other.dxf.owner == note.dxf.owner and other.dxf.style == "LAB"
    assert saved.styles.get("LAB").dxf.font == "label.ttf"
    assert saved.styles.get("LAB").dxf.width == .7
    assert other.get_xdata("APP") == note.get_xdata("APP")
    assert other.get_extension_dict()["CROSS"].tags == record.tags
    action.pop("delta")
    action["op"] = "delete"
    result = subprocess.run([common.cad_bin(), "annotate", src, "--edit", "-", "-o", deleted, "--json"],
                            text=True, input=json.dumps(spec), capture_output=True, timeout=30, check=False)
    assert result.returncode != 0 and not deleted.exists()
    assert json.loads(result.stdout)["error_code"] == "LOSSY_WRITE_REFUSED"
    assert "XRECORD" in json.loads(result.stdout)["message"]
    assert src.read_bytes() == original


@pytest.mark.parametrize("ext", ["dwg", "dxf"])
@pytest.mark.parametrize("order", ["AB", "BA", "AA"])
def test_quantized_signature_is_not_proof_of_equality(tmp_path, ext, order):
    w = 1_000_000
    rings = {k: [(0, 0), (w, 0), (w, 3), (.8*w, y), (.2*w, x), (0, 3)]
             for k, x, y in [("A", 1, 1), ("B", .5, 2.5)]}
    path = tmp_path / f"bands.{ext}"
    entities = [{"type": "polyline", "closed": True, "points": rings[k]} for k in order]
    cli("annotate", "--create", "-", "-o", path, request={"units": "mm", "entities": entities})
    # B plus the two triangles where A is higher (intersection at x=.35w).
    expected = (1.4 if order == "AA" else 1.8 + .5*.5*(.2+.15))*w
    result = cli("measure", path, "--loops", "--gap-tol", "0")
    assert result["total_net_area"] == pytest.approx(expected)
    assert result["total"] == len(set(order))
    assert sum(r["measurement"]["source_records"] for r in result["loops"]) == 2


@pytest.mark.parametrize("inner", [999.9, 999., 1000.])
@pytest.mark.parametrize("kind", ["circle", "bulge"])
def test_sampling_phase_is_not_topology(tmp_path, inner, kind):
    doc = ezdxf.new("R2013", units=4)
    block = doc.blocks.new("INNER")
    if kind == "circle":
        block.add_circle((0, 0), inner)
    else:
        block.add_lwpolyline([(-inner, 0, 1), (inner, 0, 1)], format="xyb", close=True)
    doc.modelspace().add_circle((0, 0), 1000)
    doc.modelspace().add_blockref("INNER", (0, 0), dxfattribs={"rotation": 360/128})
    path = tmp_path / "phase.dxf"
    doc.saveas(path)
    loops = cli("measure", path, "--loops")
    assert loops["total"] == (1 if inner == 1000 else 2)
    assert loops["total_net_area"] == pytest.approx(math.pi*(1e6 - (inner**2 if inner < 1000 else 0)))


@pytest.mark.parametrize("phase", [0, 360/128])
def test_straight_hole_at_edge_of_conic(tmp_path, phase):
    doc = ezdxf.new("R2013", units=4)
    doc.blocks.new("OUTER").add_circle((0, 0), 1000)
    m = doc.modelspace()
    m.add_blockref("OUTER", (0, 0), dxfattribs={"rotation": phase})
    m.add_lwpolyline([(999.95, 0), (0, 100), (0, -100)], close=True)
    path = tmp_path / "triangle.dxf"
    doc.saveas(path)
    assert cli("measure", path)["total_net_area"] == pytest.approx(math.pi*1e6 - 99995)


@pytest.mark.parametrize("closed", [True, False])
@pytest.mark.parametrize("b", [9e-7, -9e-7, 1e-8, 1e-12])
def test_shallow_bulge_survives_measurement(tmp_path, closed, b):
    c = 1e6
    doc = ezdxf.new("R2013", units=4)
    doc.modelspace().add_lwpolyline([(0, 0, b), (c, 0, 0)], format="xyb", close=closed)
    path = tmp_path / "shallow.dxf"
    doc.saveas(path)
    sag = b*c/2
    row, = cli("query", path)["entities"]
    assert row["bbox"][1 if b > 0 else 3] == pytest.approx(-sag)
    if closed:
        loops = cli("measure", path, "--loops")
        assert loops["total"] == 1
        assert loops["total_net_area"] == pytest.approx(c*c*abs(b)/3)
    else:
        lo, hi = sorted([-2*sag, -.5*sag])
        length = cli("measure", path, "--bbox", f"-1,{lo},1000001,{hi}")["total_linear_length"]
        # The shallow segment approaches a parabola; relative correction O(b^2).
        assert length == pytest.approx(c/math.sqrt(2), rel=1e-7)


@pytest.mark.parametrize("placed", [False, True])
def test_hatch_island_policy_is_a_real_edit(tmp_path, placed):
    doc = ezdxf.new("R2013", units=4)
    space = doc.blocks.new("FILL") if placed else doc.modelspace()
    if placed:
        doc.modelspace().add_blockref("FILL", (7, -11))
    hatch = space.add_hatch()
    for r, flag in [(10, 1), (6, 16), (2, 0)]:
        hatch.paths.add_polyline_path([(-r, -r), (r, -r), (r, r), (-r, r)], flags=flag)
    paths = []
    for style, expected in enumerate((272, 256, 400)):
        hatch.dxf.hatch_style = style
        path = tmp_path / f"islands-{style}.dxf"
        doc.saveas(path)
        assert cli("measure", path)["hatch_area"] == expected
        assert not cli("diff", path, path)["changes"]
        for previous in paths:
            assert cli("diff", previous, path)["modified"] == 1
        paths.append(path)


@pytest.mark.parametrize("angle", [0, 43])
@pytest.mark.parametrize("gap", [0., 1e-8, 1e-4, .01])
def test_quadratic_pair_intersects_before_flattening(tmp_path, angle, gap):
    doc = ezdxf.new("R2013", units=4)
    m = doc.blocks.new("PAIR")
    m.add_open_spline([(-10, 0), (0, 20), (10, 0)], degree=2)
    m.add_open_spline([(10, 20*(1-gap)), (0, -20*gap), (-10, 20*(1-gap))], degree=2)
    doc.modelspace().add_blockref("PAIR", (120, -90), dxfattribs={
        "rotation": angle, "xscale": -2, "yscale": .75,
    })
    path = tmp_path / "lens.dxf"
    doc.saveas(path)
    result = cli("measure", path, "--loops")
    # Integral of 20*(gap - (x/10)^2) over the two transverse roots.
    assert result["total"] == int(gap > 0)
    assert result["total_net_area"] == pytest.approx(400*gap**1.5, rel=2e-7, abs=1e-16)
    if gap:
        assert result["loops"][0]["measurement"]["area_method"] == "integrated_edges"


def test_spline_crossings_on_samples_inside_frame(tmp_path):
    doc = ezdxf.new("R2013", units=4)
    m = doc.modelspace()
    m.add_circle((0, 0), 40)
    m.add_open_spline([(-10, 0), (0, 20), (10, 0)], degree=2)
    path = tmp_path / "sample.dxf"
    doc.saveas(path)
    # Select a sampling station, then use the analytic equation for the oracle.
    spline, = cli("query", path, "--type", "SPLINE", "--include-points")["entities"]
    gap = min((x/10)**2 for x, _ in spline["points"] if abs(x) > .1)
    m.add_open_spline([(-10, 20*(1-gap)), (0, -20*gap), (10, 20*(1-gap))], degree=2)
    doc.saveas(path)
    result = cli("measure", path, "--loops")
    assert result["total"] == 2
    assert min(row["area"] for row in result["loops"]) == pytest.approx(800*gap**1.5/3)


def test_quadratic_crossings_with_nonparallel_axes(tmp_path):
    doc = ezdxf.new("R2013", units=4)
    m = doc.modelspace()
    g, k = .0001, .31
    m.add_open_spline([(-10, 0), (0, 20), (10, 0)], degree=2)
    # Change only the second span's x to 10*(u+k*(u^2-g)). The two roots
    # stay at +/-sqrt(g); the extra term in y dx is odd so the integral stays fixed.
    m.add_open_spline([
        (-10+10*k*(1-g), 20*(1-g)), (-10*k*(1+g), -20*g), (10+10*k*(1-g), 20*(1-g)),
    ], degree=2)
    path = tmp_path / "skew.dxf"
    doc.saveas(path)
    result = cli("measure", path, "--loops")
    assert result["total"] == 1
    assert result["total_net_area"] == pytest.approx(800*g**1.5/3, rel=1e-8)


def test_shallow_bulge_under_affine_placement(tmp_path):
    doc = ezdxf.new("R2013", units=4)
    block = doc.blocks.new("SEGMENT")
    block.add_lwpolyline([(0, 0, 1e-12), (1e6, 0, 0)], format="xyb", close=True)
    doc.modelspace().add_blockref("SEGMENT", (0, 0), dxfattribs={
        "rotation": 27, "xscale": -2, "yscale": .75,
    })
    path = tmp_path / "affine.dxf"
    doc.saveas(path)
    assert cli("measure", path)["total_net_area"] == pytest.approx(.5)


@pytest.mark.parametrize("b", [9e-7, 1e-8, 1e-12])
def test_separate_chord_does_not_erase_shallow_cap(tmp_path, b):
    doc = ezdxf.new("R2013", units=4)
    m = doc.modelspace()
    m.add_lwpolyline([(0, 0, b), (1e6, 0, 0)], format="xyb")
    m.add_line((1e6, 0), (0, 0))
    path = tmp_path / "separate.dxf"
    doc.saveas(path)
    assert cli("measure", path)["total_net_area"] == pytest.approx(b * 1e12 / 3)


def test_reversed_half_disk_is_not_a_second_boundary(tmp_path):
    doc = ezdxf.new("R2013", units=4)
    for sign in [-1, 1]:
        r = sign * 1000
        doc.modelspace().add_lwpolyline([(r, 0, sign), (-r, 0, 0)], format="xyb", close=True)
    path = tmp_path / "reversed.dxf"
    doc.saveas(path)
    result = cli("measure", path, "--loops")
    assert result["total"] == 1
    assert result["loops"][0]["measurement"]["source_records"] == 2
    assert result["total_net_area"] == pytest.approx(math.pi * 500000, rel=1e-10)


def test_straight_edge_cutting_a_small_cap_is_not_containment(tmp_path):
    doc = ezdxf.new("R2013", units=4)
    m = doc.modelspace()
    m.add_circle((0, 0), 1000)
    right = 999.999
    m.add_lwpolyline([(-1500, -1500), (right, -1500), (right, 1500), (-1500, 1500)], close=True)
    path = tmp_path / "cap.dxf"
    doc.saveas(path)
    # The cap adds < 0.002; treating the entire disk as a hole loses pi*1e6.
    result = cli("measure", path)
    assert result["total_net_area"] == pytest.approx((right + 1500)*3000, abs=.01)
    assert result["area_certainty"] == "approximate"


def test_analytic_straight_strip_survives_drafting_area_floor(tmp_path):
    doc = ezdxf.new("R2013", units=4)
    doc.modelspace().add_lwpolyline([(0, 0), (1e6, 0), (1e6, 1e-7), (0, 1e-7)], close=True)
    path = tmp_path / "strip.dxf"
    doc.saveas(path)
    row, = cli("measure", path, "--loops")["loops"]
    assert row["area"] == pytest.approx(.1)


@pytest.mark.parametrize("opts", [[], ["--gap-tol", "0"]])
def test_independent_complete_line_rings_keep_two_sources(tmp_path, opts):
    doc = ezdxf.new("R2013", units=4)
    for r in [1000, 999.999]:
        points = [(-r, -r), (r, -r), (r, r), (-r, r)]
        for a, b in zip(points, points[1:]+points[:1]):
            doc.modelspace().add_line(a, b)
    path = tmp_path / "squares.dxf"
    doc.saveas(path)
    loops = cli("measure", path, "--loops", *opts)
    assert loops["total_net_area"] == pytest.approx(4*.001*1999.999)
    assert loops["total"] == cli("audit", path, *opts)["closed_loops_count"] == 2
    assert [r["measurement"]["source_records"] for r in loops["loops"]] == [4, 4]


def test_selection_requires_actual_containment(tmp_path):
    doc = ezdxf.new("R2013", units=4)
    doc.modelspace().add_lwpolyline([(0, 0), (1e6, 0), (1e6, 1e6), (0, 1e6)], close=True)
    path = tmp_path / "frame.dxf"
    doc.saveas(path)
    result = cli("measure", path, "--bbox", ".5,-100,1000020,1000100")
    assert result["total_linear_length"] == 2999999
    assert result["total_net_area"] == 0


@pytest.mark.parametrize("inside", [True, False])
def test_text_in_circle_uses_real_boundary(tmp_path, inside):
    doc = ezdxf.new("R2013", units=4)
    m = doc.modelspace()
    m.add_circle((0, 0), 1000)
    r = 999.5 if inside else 1000.5
    m.add_text("MARK", height=.01).set_placement((r*math.cos(math.pi/64), r*math.sin(math.pi/64)))
    path = tmp_path / "mark.dxf"
    doc.saveas(path)
    row, = cli("measure", path, "--loops")["loops"]
    assert row["contained_texts"] == (["MARK"] if inside else [])
    top, = cli("audit", path)["top_loops"]
    assert top["label_source"] == ("contained_text" if inside else "bbox_candidate")


@pytest.mark.parametrize("height", [0, 100])
def test_joined_arcs_report_source_plane(tmp_path, height):
    doc = ezdxf.new("R2013", units=4)
    doc.modelspace().add_arc((0, 0, 0), 10, 0, 180)
    doc.modelspace().add_arc((0, 0, height), 10, 180, 360)
    path = tmp_path / "xy.dxf"
    doc.saveas(path)
    row, = cli("measure", path, "--loops")["loops"]
    assert row["area"] == pytest.approx(100*math.pi)
    assert row["measurement"]["source_plane"] == ("different_planes" if height else "horizontal")


@pytest.mark.parametrize("kind", ["circle", "arcs", "bulges", "mixed"])
@pytest.mark.parametrize("reverse", [False, True])
def test_annulus_independent_of_representation_and_order(tmp_path, kind, reverse):
    doc = ezdxf.new("R2013", units=4)
    block = doc.blocks.new("RING")
    outer, inner = 1000., 999.9999
    for r in ([inner, outer] if reverse else [outer, inner]):
        if kind == "circle" or (kind == "mixed" and r == outer):
            block.add_circle((0, 0), r)
        elif kind == "arcs":
            for a in [35, 215]:
                block.add_arc((0, 0), r, a, a + 180)
        else:
            b = -1 if reverse else 1
            block.add_lwpolyline([(-r, 0, b), (r, 0, b)], format="xyb", close=True)
    doc.modelspace().add_blockref("RING", (120, -30), dxfattribs={
        "rotation": 37, "xscale": -2, "yscale": .75,
    })
    path = tmp_path / "ring.dxf"
    doc.saveas(path)
    expected = 1.5 * math.pi * (outer - inner) * (outer + inner)
    loops = cli("measure", path, "--loops", "--no-vertices")
    assert loops["total"] == 2
    for result, key in [(loops, "total_net_area"), (cli("measure", path), "total_net_area"),
                        (cli("audit", path), "total_net_area_cad")]:
        assert result[key] == pytest.approx(expected, abs=2e-8)
        assert not result["degraded"]


@pytest.mark.parametrize("ext", ["dxf", "dwg"])
@pytest.mark.parametrize("gap", [0, .005])
def test_arc_coverage_respects_distance_not_fixed_angle(tmp_path, ext, gap):
    path = tmp_path / f"gap.{ext}"
    radius = 100000
    arcs = [{"type": "arc", "center": [0, 0], "radius": radius, "start_deg": a, "end_deg": b}
            for a, b in [(0, 180), (180 + gap, 360)]]
    cli("annotate", "--create", "-", "-o", path, request={"units": "mm", "entities": arcs})
    for options in [[], ["--gap-tol", "0.001"]]:
        result = cli("measure", path, "--loops", *options)
        assert result["total"] == int(not gap)
        assert result["total_net_area"] == pytest.approx(0 if gap else math.pi * radius**2)
    if gap:
        repaired = cli("measure", path, "--loops", "--gap-tol", "10")
        assert repaired["total"] == 1 and repaired["area_certainty"] == "approximate"


def test_explicit_gap_limit_also_caps_implicit_endpoint_clustering(tmp_path):
    doc = ezdxf.new("R2013", units=4)
    m = doc.modelspace()
    m.add_arc((0, 0), 100000, 0, 180)
    m.add_arc((0, 0), 100000, 180.00005, 360)  # 0.087 mm gap
    path = tmp_path / "small-gap.dxf"
    doc.saveas(path)
    assert cli("measure", path, "--loops")["total"] == 0
    for tol in ["0.001", "0"]:
        assert cli("measure", path, "--gap-tol", tol)["total_net_area"] == 0
        assert cli("measure", path, "--loops", "--gap-tol", tol)["total"] == 0
        assert cli("audit", path, "--gap-tol", tol)["total_net_area_cad"] == 0


def test_unresolved_curved_nesting_does_not_publish_a_solid_area(tmp_path):
    doc = ezdxf.new("R2013", units=4)
    for r in (100., 99.99999):
        doc.modelspace().add_lwpolyline([(-r, 0, 1), (r, 0, 0)], format="xyb", close=True)
    path = tmp_path / "half-disks.dxf"
    doc.saveas(path)
    stats = cli("measure", path)
    assert stats["by_layer"][0]["closed_area"] is None
    for output in [stats, cli("measure", path, "--loops"), cli("audit", path)]:
        assert output["degraded"] and output["loops_incomplete"]
        assert output["area_certainty"] == "partial"
        assert "unresolved_curve_containment" in output["degraded_reasons"]
        assert output["area_m2_unavailable_reason"] == "unresolved_curve_containment"
        assert output.get("total_net_area") is output.get("total_net_area_cad") is None
        assert output.get("total_net_area_m2") is None


@pytest.mark.parametrize("scale", [1, 1e6])
def test_open_path_does_not_gain_an_edge_before_insert(tmp_path, scale):
    doc = ezdxf.new("R2013", units=4)
    block = doc.blocks.new("OPEN")
    vertices = [(0, 0), (100, 0), (100, 100), (0, 100), (0, .5)]
    block.add_lwpolyline([(x / scale, y / scale) for x, y in vertices], close=False)
    doc.modelspace().add_blockref("OPEN", (0, 0), dxfattribs={
        "xscale": scale, "yscale": scale, "zscale": scale,
    })
    path = tmp_path / "open.dxf"
    doc.saveas(path)
    row, = cli("query", path)["entities"]
    assert not row["closed"]
    assert row["length"] == pytest.approx(399.5)
    assert cli("measure", path, "--gap-tol", "0.001")["total_net_area"] == 0


def test_scale_signed_extrusion_against_independent_reader(tmp_path):
    doc = ezdxf.new("R2013", units=4)
    m = doc.modelspace()
    items = [m.add_circle((10, 10), 5), m.add_arc((1, 2), 3, 0, 90),
             m.add_line((10, 10), (20, 20)), m.add_lwpolyline([(1, 0), (3, 4)]),
             m.add_text("A", height=2).set_placement((2, 1))]
    for i, item in enumerate(items):
        item.dxf.thickness = (-1)**i * 4
    src, dst = tmp_path / "in.dxf", tmp_path / "out.dxf"
    doc.saveas(src)
    request = {"snapshot_version": cli("query", src)["snapshot_version"], "operations": [
        {"op": "scale", "etype": e.dxftype(), "handle_hex": e.dxf.handle, "center": [0, 0], "factor": 2}
        for e in items]}
    assert cli("annotate", src, "--edit", "-", "-o", dst, request=request)["readback_verified"]
    saved = ezdxf.readfile(dst)
    for e in items:
        assert saved.entitydb[e.dxf.handle].dxf.thickness == 2 * e.dxf.thickness
    assert saved.entitydb[items[0].dxf.handle].dxf.radius == 10


@pytest.mark.parametrize("field,value", [
    ("rotation", 90), ("height", 20), ("color", 2), ("const_width", 5),
    ("elevation", 8), ("thickness", -4), ("units", 6),
])
def test_diff_distinguishes_entity_and_document_changes(tmp_path, field, value):
    doc = ezdxf.new("R2013", units=4)
    m = doc.modelspace()
    text = m.add_text("A101", height=2).set_placement((10, 10))
    poly = m.add_lwpolyline([(0, 0), (100, 0), (100, 50), (0, 50)], close=True)
    a, b = tmp_path / "a.dxf", tmp_path / "b.dxf"
    doc.saveas(a)
    if field == "units":
        doc.units = value
    else:
        setattr((text if field in ("rotation", "height") else poly).dxf, field, value)
    doc.saveas(b)
    diff = cli("diff", a, b, "--no-rotate", "--tol", "0.000001")
    if field == "units":
        assert diff["document_changes"]["insunits"] == {"from": 4, "to": 6}
        assert diff["unchanged"] == 2
    else:
        assert diff["modified"] == diff["unchanged"] == 1
    assert diff["added"] == diff["removed"] == 0


@pytest.mark.parametrize("field,value", [
    ("rotation", 90), ("height", 20), ("color", 2), ("const_width", 5),
    ("elevation", 8), ("thickness", -4),
])
def test_diff_inside_block(tmp_path, field, value):
    doc = ezdxf.new("R2013", units=4)
    m = doc.blocks.new("LABEL")
    m.add_circle((0, 0), 100)
    text = m.add_text("A1", height=2)
    poly = m.add_lwpolyline([(0, 0), (20, 0)])
    doc.modelspace().add_blockref("LABEL", (0, 0))
    a, b = tmp_path / "a.dxf", tmp_path / "b.dxf"
    doc.saveas(a)
    setattr((text if field in ("rotation", "height") else poly).dxf, field, value)
    doc.saveas(b)
    diff = cli("diff", a, b, "--no-rotate")
    assert diff["modified"] == 1
    assert diff["changes"][0]["entity_type"] == "INSERT"


@pytest.mark.parametrize("in_block", [False, True])
@pytest.mark.parametrize("kind,tag,field,value", [
    ("TEXT", "width", "width_factor", 2),
    ("TEXT", "text_generation_flag", "generation_flags", 2),
    ("MTEXT", "width", "rectangle_width", 20),
    ("DIMENSION", "text_rotation", "text_rotation_rad", 20),
    ("HATCH", "pattern_angle", "pattern_angle_rad", .1),
    ("HATCH", "dashes", "pattern_lines", [.5, -1.25]),
])
def test_presentation_source_diff_and_roundtrip(tmp_path, in_block, kind, tag, field, value):
    doc = ezdxf.new("R2013", units=4)
    space = doc.blocks.new("DETAIL") if in_block else doc.modelspace()
    if in_block:
        doc.modelspace().add_blockref("DETAIL", (70, 18), dxfattribs={"rotation": 30, "xscale": 2})
    if kind == "TEXT":
        entity = space.add_text("A", height=2)
    elif kind == "MTEXT":
        entity = space.add_mtext("A", dxfattribs={"char_height": 2, "width": 10})
    elif kind == "DIMENSION":
        dim = space.add_linear_dim(base=(0, 3), p1=(0, 0), p2=(10, 0))
        dim.render()
        entity = dim.dimension
    else:
        entity = space.add_hatch()
        entity.paths.add_polyline_path([(0, 0), (5, 0), (5, 5), (0, 5)], is_closed=True)
        entity.set_pattern_fill("ANSI31")
    a, b, saved = (tmp_path / name for name in ("a.dxf", "b.dxf", "saved.dxf"))
    doc.saveas(a)
    if tag == "dashes":
        entity.pattern.lines[0].dash_length_items = value
    else:
        setattr(entity.dxf, tag, value)
    doc.saveas(b)
    change, = cli("diff", a, b, "--no-rotate")["changes"]
    assert change["status"] == "modified"
    assert change["entity_type"] == ("INSERT" if in_block else kind)
    assert not cli("diff", b, b, "--no-rotate")["changes"]
    handle = entity.dxf.handle
    row, = cli("query", b, "--source", handle)["entities"]
    definition = cli("query", b, "--source", row["source_ref"])["definition"]
    assert definition["explicit_presence"] == "insufficient_evidence"
    assert definition["presentation"]["kind"] == kind
    if tag == "dashes":
        assert definition["pattern_lines"][0]["dash_lengths"] == value
    else:
        assert definition["presentation"][field] == pytest.approx(
            math.radians(value) if field.endswith("_rad") else value)
    assert not cli("annotate", b, "--note", "40,60,CHECK", "-o", saved, "--strict-lossless")["degraded"]
    reread = ezdxf.readfile(saved).entitydb[handle]
    actual = reread.pattern.lines[0].dash_length_items if tag == "dashes" else reread.dxf.get(tag)
    assert actual == pytest.approx(value)


@pytest.mark.parametrize("nesting", [0, 1, 2])
@pytest.mark.parametrize("size", [1e-3, 1e6])
@pytest.mark.parametrize("change", ["loops", "families", "derived_flag"])
def test_hatch_storage_order_is_not_a_diff(tmp_path, nesting, size, change):
    """Loops and pattern families are sets; only a real flag change is a change."""
    outer = [(0, 0), (4 * size, 0), (4 * size, 3 * size), (0, 3 * size)]
    hole = [(size, size), (2 * size, size), (2 * size, 2 * size), (size, 2 * size)]
    island = [(1.25 * size, 1.25 * size), (1.75 * size, 1.25 * size),
              (1.75 * size, 1.75 * size), (1.25 * size, 1.75 * size)]

    def build(path, reorder):
        doc = ezdxf.new("R2010", units=4)
        space = doc.modelspace()
        for depth in range(nesting):
            block = doc.blocks.new(f"HATCH{depth}")
            space.add_blockref(block.name, (10 * size, 0), dxfattribs={"rotation": 30})
            space = block
        h = space.add_hatch(color=1)
        h.set_pattern_fill("ANSI37", scale=size)
        loops = [(outer, 1 | 2), (hole, 16 | 2), (island, 16 | 2)]
        if reorder == "loops":
            loops = loops[::-1]
        elif reorder == "families":
            h.pattern.lines.reverse()
        elif reorder == "derived_flag":
            loops[1] = (hole, 16 | 4 | 2)
        for pts, flags in loops:
            h.paths.add_polyline_path(pts, is_closed=True, flags=flags)
        doc.modelspace().add_line((0, -size), (4 * size, -size))
        doc.saveas(path)

    a, b = tmp_path / "a.dxf", tmp_path / "b.dxf"
    build(a, None)
    build(b, change)
    diff = cli("diff", a, b)
    if change == "derived_flag":
        change_row, = diff["changes"]
        assert change_row["status"] == "modified"
        assert change_row["entity_type"] == ("INSERT" if nesting else "HATCH")
    else:
        assert diff["total_changes"] == 0, diff["changes"]
        assert diff["unchanged"] == 2


def test_style_definition_and_inline_format_are_not_plain_text(tmp_path):
    doc = ezdxf.new("R2013", units=4)
    style = doc.styles.new("LAB", dxfattribs={"font": "a.ttf"})
    doc.modelspace().add_text("Title", dxfattribs={"style": "LAB"})
    mtext = doc.modelspace().add_mtext("Title", dxfattribs={"style": "LAB"})
    a, b, c = (tmp_path / name for name in ("a.dxf", "b.dxf", "c.dxf"))
    doc.saveas(a)
    style.dxf.font = "b.ttf"
    doc.saveas(b)
    mtext.text = r"{\C1;Title}"
    doc.saveas(c)
    assert cli("diff", a, b)["modified"] == 2
    change, = cli("diff", b, c)["changes"]
    assert change["entity_type"] == "MTEXT" and change["status"] == "modified"
    row, = cli("query", c, "--source", mtext.dxf.handle)["entities"]
    detail = cli("query", c, "--source", row["source_ref"])
    assert detail["display_text"] == "Title"
    assert detail["definition"]["text_style"]["font_file"] == "b.ttf"
    assert detail["definition"]["value"] == mtext.text


def test_dimension_source_distinguishes_override_from_geometry(tmp_path):
    from test_layer_contracts import _mcp

    import cadpeek

    doc = ezdxf.new("R2013", units=4)
    dim = doc.modelspace().add_linear_dim(base=(0, 3), p1=(0, 0), p2=(10, 0), text="90")
    dim.render()
    path = tmp_path / "override.dxf"
    doc.saveas(path)
    row, = cli("query", path, "--layout", "Model", "--source", dim.dimension.dxf.handle)["entities"]
    ref = row["source_ref"]
    query = cli("query", path, "--layout", "Model", "--source", ref)
    measure = _mcp("measure", path, source=ref)
    py_row, = cadpeek.query_entities(path, layout="Model", source=dim.dimension.dxf.handle)["entities"]
    assert py_row["source_ref"] == ref
    assert cadpeek.query_entities(path, layout="Model", source=ref)["definition"] == query["definition"]
    assert cadpeek.stats_drawing(path, layout="Model", source=ref)["definition"] == measure["definition"]
    assert query["definition"] == measure["definition"]
    assert measure["definition"]["measurement"] == 10
    assert measure["definition"]["measurement_unit"] == "drawing_units"
    assert measure["definition"]["geometry"]["second_point"] == [10, 0, 0]
    assert measure["definition"]["text_override"] == measure["display_text"] == "90"
    assert measure["length_xy"] is None
    dim.dimension.dxf.text = "100"
    doc.saveas(path)
    with pytest.raises((ValueError, RuntimeError), match="StaleSource"):
        cadpeek.stats_drawing(path, layout="Model", source=ref)


@pytest.mark.parametrize("in_block", [False, True])
def test_widths_follow_edge_direction_and_text_wraps_at_a_turn(tmp_path, in_block):
    doc = ezdxf.new("R2013", units=4)
    model = doc.modelspace()
    target = model
    if in_block:
        target = doc.blocks.new("MARK")
        model.add_blockref("MARK", (0, 0))
    target.add_circle((0, 0), 100)
    text = target.add_text("A", height=2)
    poly = target.add_lwpolyline([(0, 0, 1, 2), (10, 0, 3, 4), (10, 10, 0, 0)], format="xyse")
    a, b = tmp_path / "a.dxf", tmp_path / "b.dxf"
    doc.saveas(a)
    text.dxf.rotation = 360
    poly.set_points([(10, 10, 4, 3), (10, 0, 2, 1), (0, 0, 0, 0)], format="xyse")
    doc.saveas(b)
    assert cli("diff", a, b, "--no-rotate")["total_changes"] == 0
    poly[0] = (10, 10, 3, 4, 0)
    doc.saveas(b)
    assert cli("diff", a, b, "--no-rotate")["modified"] == 1
