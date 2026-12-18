"""P0 net-area, planar contour closure, and exact curve-containment regression tests.

All geometries in this module are purely synthetic minimal mathematical constructions
with closed-form analytical oracles. Driven exclusively through the CLI subprocess
(`MAIYULAO_CAD_BIN` / `CADPEEK_CLI_BIN`) so sandbox builds are verified independently
of any pre-installed Python wheel.
"""
from __future__ import annotations

import json
import math
import subprocess
from pathlib import Path

import common
import pytest

ezdxf = pytest.importorskip("ezdxf")
shapely = pytest.importorskip("shapely")


def run_cli(*args: object) -> dict:
    cmd = [common.cad_bin(), *(str(a) for a in args), "--json"]
    out = subprocess.check_output(cmd, text=True, timeout=60)
    return json.loads(out)


def assert_cross_entry_area_conservation(
    dxf_path: Path,
    expected_net: float,
    *,
    expected_gross: float | None = None,
    expected_loops: int | None = None,
    rel: float = 1e-6,
    abs_tol: float = 1e-8,
    extra_args: tuple[str, ...] = (),
) -> tuple[dict, dict, dict]:
    measure = run_cli("measure", dxf_path, "--layout", "Model", *extra_args)
    loops = run_cli("measure", dxf_path, "--layout", "Model", "--loops", "--no-vertices", *extra_args)
    audit = run_cli("audit", dxf_path, "--layout", "Model", *extra_args)

    assert measure["ok"] and loops["ok"] and audit["ok"]
    assert not measure["loops_incomplete"]
    assert not loops["loops_incomplete"]
    assert not audit["loops_incomplete"]

    m_net = measure["total_net_area"]
    l_net = loops["total_net_area"]
    a_net = audit["total_net_area_cad"]

    assert m_net == pytest.approx(expected_net, rel=rel, abs=abs_tol)
    assert l_net == pytest.approx(m_net, rel=1e-12, abs=1e-12)
    assert a_net == pytest.approx(m_net, rel=1e-12, abs=1e-12)
    assert measure["area_certainty"] == loops["area_certainty"] == audit["area_certainty"]

    if expected_gross is not None:
        assert measure["total_gross_area"] == pytest.approx(expected_gross, rel=rel, abs=abs_tol)
        assert loops["total_gross_area"] == pytest.approx(expected_gross, rel=rel, abs=abs_tol)
        assert audit["total_gross_area_cad"] == pytest.approx(expected_gross, rel=rel, abs=abs_tol)

    if expected_loops is not None:
        assert loops["total"] == expected_loops
        assert audit["closed_loops_count"] == expected_loops

    return measure, loops, audit


@pytest.mark.parametrize("end_gap", [0.0, 1e-9])
@pytest.mark.parametrize("placed_mirror", [False, True])
def test_geometrically_closed_fillet_polyline_ignores_adjacent_open_breakline(
    tmp_path: Path, end_gap: float, placed_mirror: bool
) -> None:
    """An unflagged LWPOLYLINE returning to its start point stays an intact closed contour
    and never donates its wall to close an adjacent open break-line bay."""
    doc = ezdxf.new("R2013", units=6)
    target = doc.blocks.new("PART") if placed_mirror else doc.modelspace()

    # Right closed profile: 20 x 50 rectangle with radius-4 top-left 90-deg fillet.
    # Bulge for 90-deg CCW turn is tan(pi/8) = sqrt(2) - 1; here walk is CCW:
    # (0,0) -> (20,0) -> (20,50) -> (4,50)[bulge=tan(pi/8)] -> (0,46) -> (0, end_gap)
    b90 = math.sqrt(2.0) - 1.0
    target.add_lwpolyline(
        [
            (0.0, 0.0, 0.0),
            (20.0, 0.0, 0.0),
            (20.0, 50.0, 0.0),
            (4.0, 50.0, b90),
            (0.0, 46.0, 0.0),
            (0.0, end_gap, 0.0),
        ],
        format="xyb",
        close=False,
    )

    # Adjacent open break-line bay on [-30, 0] x [0, 46] that touches x=0 at (0,0) and (0,46)
    # plus an interior T-segment splitting the rectangle if noded as open linework.
    target.add_line((0.0, 46.0), (-30.0, 46.0))
    target.add_lwpolyline(
        [(-30.0, 46.0), (-30.0, 26.0), (-32.0, 24.0), (-28.0, 22.0), (-30.0, 20.0), (-30.0, 0.0)],
        close=False,
    )
    target.add_line((-30.0, 0.0), (0.0, 0.0))
    target.add_line((0.0, 25.0), (20.0, 25.0))  # interior chord, dangling once contour stays intact

    scale = 2.5 if placed_mirror else 1.0
    if placed_mirror:
        doc.modelspace().add_blockref(
            "PART", (400.0, -250.0), dxfattribs={"xscale": -scale, "yscale": scale, "rotation": 33.0}
        )

    dxf = tmp_path / "closed_fillet_breakline.dxf"
    doc.saveas(dxf)

    # Query must preserve native DXF open flag and open path length.
    q_polys = run_cli("query", dxf, "--layout", "Model", "--type", "LWPOLYLINE")["entities"]
    assert all(not e["closed"] for e in q_polys)

    # Exact analytic area of 20x50 box minus (4x4 - pi*4^2/4) corner = 1000 - (16 - 4*pi) = 984 + 4*pi.
    expected = (984.0 + 4.0 * math.pi) * (scale ** 2)
    assert_cross_entry_area_conservation(
        dxf, expected, expected_gross=expected, expected_loops=1, rel=1e-7
    )


def test_collinear_retraced_and_gap_limited_open_polylines_do_not_form_false_faces(
    tmp_path: Path,
) -> None:
    """Negative counterpart: 1D retraced open polylines and open polylines exceeding --gap-tol
    must never be promoted to closed area contours."""
    doc = ezdxf.new("R2013", units=4)
    msp = doc.modelspace()
    # 1D collinear retraced LWPOLYLINE returning to start
    msp.add_lwpolyline([(0.0, 0.0), (15.0, 0.0), (30.0, 0.0), (0.0, 0.0)], close=False)
    # Nearly closed square with a 5e-5 gap, tested with --gap-tol 0
    msp.add_lwpolyline(
        [(0.0, 10.0), (50.0, 10.0), (50.0, 60.0), (0.0, 60.0), (0.0, 10.00005)], close=False
    )
    dxf = tmp_path / "open_negatives.dxf"
    doc.saveas(dxf)

    assert_cross_entry_area_conservation(
        dxf, 0.0, expected_gross=0.0, expected_loops=0, extra_args=("--gap-tol", "0")
    )


@pytest.mark.parametrize("placed", [False, True])
def test_microgap_slot_polylines_crossing_stitched_bars_preserve_hole_union(
    tmp_path: Path, placed: bool
) -> None:
    """5-vertex unflagged slot LWPOLYLINEs (1e-9 closing micro-gap) crossing stitched vertical
    hole bars inside an outer plate must union at depth=1 rather than planar-shattering."""
    doc = ezdxf.new("R2013", units=6)
    space = doc.blocks.new("PANEL") if placed else doc.modelspace()

    # Outer plate: 100 x 60 = 6000
    space.add_lwpolyline([(0, 0), (100, 0), (100, 60), (0, 60)], close=True)

    # Two horizontal slot holes (80 x 6 each = 480) drawn as 5-vertex close=False with 1e-9 gap
    for y0 in (18.0, 36.0):
        y1 = y0 + 6.0
        space.add_lwpolyline(
            [(10.0, y0), (90.0, y0), (90.0, y1), (10.0, y1), (10.0, y0 + 1e-9)],
            close=False,
        )

    # Two vertical hole bars (10 x 40 each = 400) stitched from loose LINEs + duplicate edge
    for x0 in (30.0, 60.0):
        x1 = x0 + 10.0
        pts = [(x0, 10.0), (x1, 10.0), (x1, 50.0), (x0, 50.0)]
        for a, b in zip(pts, pts[1:] + pts[:1]):
            space.add_line(a, b)
        space.add_line(pts[0], pts[1])  # duplicate coincident edge

    scale = 1.75 if placed else 1.0
    if placed:
        doc.modelspace().add_blockref(
            "PANEL", (-900.0, 650.0), dxfattribs={"xscale": -scale, "yscale": scale, "rotation": 41.0}
        )

    dxf = tmp_path / "crossed_slots_panel.dxf"
    doc.saveas(dxf)

    # Depth-1 hole union: 2*(80*6) + 2*(10*40) - 4*(10*6) = 960 + 800 - 240 = 1520.
    # Net area: 6000 - 1520 = 4480.
    expected_gross = 6000.0 * (scale ** 2)
    expected_net = 4480.0 * (scale ** 2)
    assert_cross_entry_area_conservation(
        dxf, expected_net, expected_gross=expected_gross, expected_loops=5, rel=1e-7
    )


@pytest.mark.parametrize("delta", [1e-4, 0.0, -5e-13, -1e-3])
@pytest.mark.parametrize("scale", [1.0, 1e3])
@pytest.mark.parametrize("as_bulge", [False, True])
def test_tangent_and_perturbed_circle_in_tsplit_square_with_deep_nesting(
    tmp_path: Path, delta: float, scale: float, as_bulge: bool
) -> None:
    """Tangent and two-sided perturbed circle inside a 5-vertex (T-junction split) stitched
    square at a distant world offset, with 4 levels of concentric nesting."""
    doc = ezdxf.new("R2013", units=6)
    msp = doc.modelspace()
    ox, oy = 320.0 * scale, 240.0 * scale

    # Depth 0 outer plate: [-40, 40]^2 -> area 6400 * scale^2
    R_plate = 40.0 * scale
    msp.add_lwpolyline(
        [
            (ox - R_plate, oy - R_plate),
            (ox + R_plate, oy - R_plate),
            (ox + R_plate, oy + R_plate),
            (ox - R_plate, oy + R_plate),
        ],
        close=True,
    )

    # Depth 1 stitched square [-10, 10]^2 -> area 400 * scale^2, with a T-stem splitting
    # the left vertical edge into 2 collinear segments so the stitched polygon has 5 vertices.
    h = 10.0 * scale
    msp.add_line((ox - h, oy - h), (ox + h, oy - h))
    msp.add_line((ox + h, oy - h), (ox + h, oy + h))
    msp.add_line((ox + h, oy + h), (ox - h, oy + h))
    msp.add_line((ox - h, oy + h), (ox - h, oy - h))
    msp.add_line((ox - 15.0 * scale, oy - 3.0 * scale), (ox - h, oy - 3.0 * scale))  # T-junction stem

    r1 = h * (1.0 - delta)
    r2 = 7.0 * scale
    r3 = 4.0 * scale
    for idx, rad in enumerate((r1, r2, r3)):
        if as_bulge:
            sign = -1.0 if idx % 2 else 1.0
            msp.add_lwpolyline(
                [(ox - rad, oy, sign), (ox + rad, oy, sign)], format="xyb", close=True
            )
        else:
            msp.add_circle((ox, oy), rad)

    dxf = tmp_path / "tangent_deep_nested.dxf"
    doc.saveas(dxf)

    plate_area = (2.0 * R_plate) ** 2
    sq_area = (2.0 * h) ** 2
    if delta >= -1e-12:
        # Certified inside the 5-vertex square: depths are 0 (plate), 1 (sq), 2 (r1), 3 (r2), 4 (r3)
        expected_net = plate_area - sq_area + math.pi * (r1 ** 2 - r2 ** 2 + r3 ** 2)
    else:
        # Protrudes beyond all 4 sides of the square: sq and r1 both have depth=1; r2 depth=2; r3 depth=3
        t = h / r1
        cap = r1 ** 2 * (math.acos(t) - t * math.sqrt(1.0 - t * t))
        union_d1 = sq_area + 4.0 * cap
        expected_net = plate_area - union_d1 + math.pi * (r2 ** 2 - r3 ** 2)

    assert_cross_entry_area_conservation(
        dxf, expected_net, expected_gross=plate_area, expected_loops=5, rel=1e-6
    )


@pytest.mark.parametrize("placed_transform", [False, True])
def test_coaxial_and_offcenter_internally_tangent_ellipses(
    tmp_path: Path, placed_transform: bool
) -> None:
    """Concentric ellipses sharing the exact same major axis (tangent at two antipodal vertices)
    and an off-center internally tangent circle/ellipse must resolve cleanly without
    `unresolved_curve_containment`."""
    doc = ezdxf.new("R2013", units=0)
    space = doc.blocks.new("ELLIPSES") if placed_transform else doc.modelspace()

    # Outer frame: 200 x 120 = 24000
    space.add_lwpolyline([(-100, -60), (100, -60), (100, 60), (-100, 60)], close=True)

    # Group A at (-40, 0): 4 concentric ellipses sharing major semi-axis a=25, b in [20, 16, 12, 8]
    cx_a, cy_a = -40.0, 0.0
    a_axis = 25.0
    b_axes = (20.0, 16.0, 12.0, 8.0)
    for b_axis in b_axes:
        space.add_ellipse((cx_a, cy_a), major_axis=(a_axis, 0.0), ratio=b_axis / a_axis)

    # Group B at (+45, 0): outer ellipse (a=24, b=15) containing an internally tangent circle
    # of radius r=9 centered at (45, 15 - 9) = (45, 6) touching the top co-vertex (45, 15)!
    space.add_ellipse((45.0, 0.0), major_axis=(24.0, 0.0), ratio=15.0 / 24.0)
    space.add_circle((45.0, 6.0), 9.0)

    det_scale = 1.0
    if placed_transform:
        sx, sy = -1.6, 0.85
        det_scale = abs(sx * sy)
        doc.modelspace().add_blockref(
            "ELLIPSES", (785.0, -304.0), dxfattribs={"xscale": sx, "yscale": sy, "rotation": 28.0}
        )

    dxf = tmp_path / "tangent_ellipses.dxf"
    doc.saveas(dxf)

    group_a_hole = math.pi * a_axis * (b_axes[0] - b_axes[1] + b_axes[2] - b_axes[3])
    group_b_hole = math.pi * (24.0 * 15.0 - 9.0 * 9.0)
    expected_gross = 24000.0 * det_scale
    expected_net = (24000.0 - group_a_hole - group_b_hole) * det_scale

    measure, _, _ = assert_cross_entry_area_conservation(
        dxf, expected_net, expected_gross=expected_gross, expected_loops=7, rel=1e-7
    )
    assert not measure["degraded"]


def test_protruding_inner_ellipse_is_unioned_not_subtracted(tmp_path: Path) -> None:
    """Negative perturbation for conic-in-conic: shifting an inner circle slightly past the
    co-vertex of an outer ellipse rejects containment and computes their Boolean union."""
    doc = ezdxf.new("R2013", units=4)
    msp = doc.modelspace()
    msp.add_ellipse((0.0, 0.0), major_axis=(20.0, 0.0), ratio=0.5)  # a=20, b=10, area=200*pi
    msp.add_circle((0.0, 5.5), 5.0)  # top reaches y=10.5 > 10.0 -> protrudes!

    dxf = tmp_path / "protruding_conic.dxf"
    doc.saveas(dxf)

    # Independent high-resolution Shapely reference for Ellipse U Circle
    ts = [2.0 * math.pi * i / 4096 for i in range(4096)]
    ell = shapely.Polygon([(20.0 * math.cos(t), 10.0 * math.sin(t)) for t in ts])
    cir = shapely.Polygon([(5.0 * math.cos(t), 5.5 + 5.0 * math.sin(t)) for t in ts])
    expected = shapely.union(ell, cir).area

    assert expected > 200.0 * math.pi
    assert_cross_entry_area_conservation(
        dxf, expected, expected_gross=expected, expected_loops=2, rel=1e-5
    )


@pytest.mark.parametrize("protrude", [0.0, 1e-2])
def test_inscribed_straight_polygons_in_circle_at_distant_world_origin(
    tmp_path: Path, protrude: float
) -> None:
    """Straight-edged polygons (both stitched LINE triangles and LWPOLYLINE quads) whose
    vertices lie directly on a CIRCLE boundary at distant world coordinates must be
    certified contained (`protrude == 0`), and rejected when pushed outside (`protrude > 0`)."""
    doc = ezdxf.new("R2013", units=6)
    msp = doc.modelspace()
    ox, oy = 310.0, 190.0
    msp.add_lwpolyline([(ox - 30, oy - 30), (ox + 30, oy - 30), (ox + 30, oy + 30), (ox - 30, oy + 30)], close=True)

    r = 4.0
    msp.add_circle((ox, oy), r)

    # Inscribed stitched triangle in upper half of circle with vertices on r*(1 + protrude)
    angles = (0.15 * math.pi, 0.5 * math.pi, 0.85 * math.pi)
    tri = [
        (
            ox + r * (1.0 + (protrude if k == 1 else 0.0)) * math.cos(a),
            oy + r * (1.0 + (protrude if k == 1 else 0.0)) * math.sin(a),
        )
        for k, a in enumerate(angles)
    ]
    for p, q in zip(tri, tri[1:] + tri[:1]):
        msp.add_line(p, q)

    # Inscribed LWPOLYLINE rectangle/chord-quad in lower half with two corners on the circle
    y_bot = -2.4
    x_half = math.sqrt(r * r - y_bot * y_bot)  # 3.2 -> exact radius 4.0!
    quad = [(ox - x_half, oy + y_bot), (ox + x_half, oy + y_bot), (ox + 2.0, oy - 0.5), (ox - 2.0, oy - 0.5)]
    msp.add_lwpolyline(quad, close=True)

    dxf = tmp_path / "inscribed_in_circle.dxf"
    doc.saveas(dxf)

    outer_sq = 3600.0
    tri_poly = shapely.Polygon(tri)
    quad_poly = shapely.Polygon(quad)
    ts = [2.0 * math.pi * i / 4096 for i in range(4096)]
    cir_poly = shapely.Polygon([(ox + r * math.cos(t), oy + r * math.sin(t)) for t in ts])

    if protrude == 0.0:
        # Both tri and quad sit at depth=2 inside the depth=1 circle!
        expected = outer_sq - math.pi * r * r + tri_poly.area + quad_poly.area
    else:
        # Protruding tri sits at depth=1 (unioned with circle), quad stays at depth=2!
        expected = outer_sq - shapely.union(cir_poly, tri_poly).area + quad_poly.area

    measure, _, _ = assert_cross_entry_area_conservation(
        dxf, expected, expected_gross=outer_sq, expected_loops=4, rel=1e-5
    )
    assert not measure["degraded"]


@pytest.mark.parametrize("reverse_curves", [False, True])
@pytest.mark.parametrize("mirror_insert", [False, True])
def test_mixed_spline_arc_line_containment_and_orientation_invariance(
    tmp_path: Path, reverse_curves: bool, mirror_insert: bool
) -> None:
    """Mixed boundary outer loop (quadratic SPLINE arch + semicircle ARC) containing a mixed
    D-shape hole (ARC + LINE) and a CIRCLE hole, invariant under curve reversal and mirror INSERT."""
    doc = ezdxf.new("R2013", units=4)
    space = doc.blocks.new("MIXED") if mirror_insert else doc.modelspace()

    # Outer loop: upper parabola y = 40*(1 - (x/20)^2) via degree-2 Bezier [(-20,0),(0,80),(20,0)]
    # Wait: Bezier controls (-20,0), (0,40), (20,0) -> midpoint at t=0.5 is (0, 20), area above y=0 is 2/3 * 40 * 20 = 1600/3.
    arch_ctrl = [(-20.0, 0.0), (0.0, 40.0), (20.0, 0.0)]
    if reverse_curves:
        arch_ctrl = list(reversed(arch_ctrl))
    space.add_open_spline(arch_ctrl, degree=2)
    space.add_arc((0.0, 0.0), 20.0, 180.0, 360.0)

    # Inner mixed D-shape hole in lower half: semicircle ARC centered at (0, -2) of radius 8 (180..360) + LINE
    space.add_arc((0.0, -2.0), 8.0, 180.0, 360.0)
    if reverse_curves:
        space.add_line((8.0, -2.0), (-8.0, -2.0))
    else:
        space.add_line((-8.0, -2.0), (8.0, -2.0))

    # Second inner circle hole in upper parabolic half: center (0, 8), radius 3
    space.add_circle((0.0, 8.0), 3.0)

    scale = 3.0 if mirror_insert else 1.0
    if mirror_insert:
        doc.modelspace().add_blockref(
            "MIXED", (-150.0, 220.0), dxfattribs={"xscale": -scale, "yscale": scale, "rotation": 23.0}
        )

    dxf = tmp_path / "mixed_curve_containment.dxf"
    doc.saveas(dxf)

    outer_area = (1600.0 / 3.0) + 0.5 * math.pi * (20.0 ** 2)
    hole_d = 0.5 * math.pi * (8.0 ** 2)
    hole_c = math.pi * (3.0 ** 2)
    expected_gross = outer_area * (scale ** 2)
    expected_net = (outer_area - hole_d - hole_c) * (scale ** 2)

    assert_cross_entry_area_conservation(
        dxf, expected_net, expected_gross=expected_gross, expected_loops=3, rel=1e-6
    )


def test_ambiguous_narrow_nonconic_curves_remain_partial_never_zero(tmp_path: Path) -> None:
    """Negative contract: genuinely unresolved narrow non-conic curved boundaries must keep
    `partial` certainty and `unresolved_curve_containment` rather than guessing or returning 0."""
    doc = ezdxf.new("R2013", units=4)
    msp = doc.modelspace()
    for r in (80.0, 79.999995):
        msp.add_lwpolyline([(-r, 0.0, 1.0), (r, 0.0, 0.0)], format="xyb", close=True)

    dxf = tmp_path / "unresolved_narrow_halfdisks.dxf"
    doc.saveas(dxf)

    for verb, key in [("measure", "total_net_area"), ("audit", "total_net_area_cad")]:
        res = run_cli(verb, dxf, "--layout", "Model")
        assert res["degraded"] and res["loops_incomplete"]
        assert res["area_certainty"] == "partial"
        assert "unresolved_curve_containment" in res["degraded_reasons"]
        assert res.get(key) is None


def test_near_duplicate_bulge_circles_at_world_offset_union_without_unresolved(tmp_path: Path) -> None:
    """Near-duplicate full-conic bulge polylines displaced by sub-nanometer world-coordinate
    roundoff must Boolean-union as siblings (not fail with `unresolved_curve_containment`
    and not annihilate as nested shell+hole)."""
    doc = ezdxf.new("R2013", units=4)
    msp = doc.modelspace()
    ox, oy, r = 160.0, 150.0, 0.08
    msp.add_lwpolyline([(ox - r, oy, 1.0), (ox + r, oy, 1.0)], format="xyb", close=True)
    dr = r * (1.0 - 9.0e-11)
    dx = 1.1e-10
    msp.add_lwpolyline([(ox + dx - dr, oy, 1.0), (ox + dx + dr, oy, 1.0)], format="xyb", close=True)

    dxf = tmp_path / "near_duplicate_bulge_circles.dxf"
    doc.saveas(dxf)

    expected = math.pi * (r ** 2)
    assert_cross_entry_area_conservation(
        dxf, expected, expected_gross=expected, expected_loops=2, rel=1e-5
    )
