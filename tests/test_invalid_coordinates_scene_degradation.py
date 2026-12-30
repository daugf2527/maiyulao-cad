"""Issue #1035: entities whose coordinates, radius or bulge are NaN/Inf/out of range.

The loader probe counts them in ``probe.invalid_entities`` and ``render``/``inspect`` report
``invalid_coordinates(N)``. ``measure``, ``measure --loops``, ``audit`` and ``query`` share the
scene cache and must say the same thing, and a polyline whose bulge names no arc must be
skipped instead of being measured as its chords with an ``exact`` certainty.
"""
import json
import subprocess

import common
import pytest

HEADER = "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1015\n0\nENDSEC\n"
LINES = (
    "0\nLINE\n8\n0\n10\n0\n20\n0\n30\n0\n11\n100\n21\n0\n31\n0\n"
    "0\nLINE\n8\n0\n10\n100\n20\n0\n30\n0\n11\n100\n21\n50\n31\n0\n"
)
CLEAN_LENGTH = 150.0


def lwpoly(points, closed, layer="0"):
    body = f"0\nLWPOLYLINE\n8\n{layer}\n90\n{len(points)}\n70\n{1 if closed else 0}\n"
    for x, y, bulge in points:
        body += f"10\n{x}\n20\n{y}\n"
        if bulge is not None:
            body += f"42\n{bulge}\n"
    return body


TRIANGLE_NAN = lwpoly([(0, 0, "nan"), (10, 0, None), (10, 10, None)], closed=True)


def polyline2d(first_z, closed=True):
    """Heavy 2D POLYLINE whose first VERTEX stores ``first_z`` (the plane uses group 30 of the
    POLYLINE header as elevation, so plan geometry never reads a vertex Z)."""
    body = f"0\nPOLYLINE\n8\n0\n66\n1\n10\n0\n20\n0\n30\n0\n70\n{1 if closed else 0}\n"
    for (x, y), z in zip([(0, 0), (10, 0), (10, 10)], [first_z, 0, 0]):
        body += f"0\nVERTEX\n8\n0\n10\n{x}\n20\n{y}\n30\n{z}\n70\n0\n"
    return body + "0\nSEQEND\n8\n0\n"


def polyline3d(first_z):
    body = "0\nPOLYLINE\n8\n0\n66\n1\n10\n0\n20\n0\n30\n0\n70\n8\n"
    for (x, y), z in zip([(0, 0), (30, 40)], [first_z, 0]):
        body += f"0\nVERTEX\n8\n0\n10\n{x}\n20\n{y}\n30\n{z}\n70\n32\n"
    return body + "0\nSEQEND\n8\n0\n"


def leader(first_z):
    return (f"0\nLEADER\n8\n0\n100\nAcDbLeader\n76\n2\n10\n0\n20\n0\n30\n{first_z}\n"
            "10\n30\n20\n40\n30\n0\n")


def line_z(start_z):
    return f"0\nLINE\n8\n0\n10\n0\n20\n0\n30\n{start_z}\n11\n30\n21\n40\n31\n0\n"


def lwpoly_normal(nz, nx=0):
    """Closed 10x10 right triangle (perimeter 20 + 10*sqrt(2)) on extrusion ``(nx, 0, nz)``."""
    return (f"0\nLWPOLYLINE\n8\n0\n90\n3\n70\n1\n210\n{nx}\n220\n0\n230\n{nz}\n"
            "10\n0\n20\n0\n10\n10\n20\n0\n10\n10\n20\n10\n")


def polyline2d_normal(nz):
    body = f"0\nPOLYLINE\n8\n0\n66\n1\n10\n0\n20\n0\n30\n0\n70\n1\n210\n0\n220\n0\n230\n{nz}\n"
    for x, y in [(0, 0), (10, 0), (10, 10)]:
        body += f"0\nVERTEX\n8\n0\n10\n{x}\n20\n{y}\n30\n0\n70\n0\n"
    return body + "0\nSEQEND\n8\n0\n"


def ellipse_sweep(start, end):
    """Ellipse a=10, b=5 sweeping parameters ``start`` -> ``end`` (group codes 41/42)."""
    return ("0\nELLIPSE\n8\n0\n100\nAcDbEllipse\n10\n0\n20\n0\n30\n0\n"
            f"11\n10\n21\n0\n31\n0\n40\n0.5\n41\n{start}\n42\n{end}\n")


def circle_normal(nz, nx=0):
    """Circle r=5 (perimeter 10*pi) on extrusion ``(nx, 0, nz)``."""
    return f"0\nCIRCLE\n8\n0\n10\n10\n20\n10\n30\n0\n40\n5\n210\n{nx}\n220\n0\n230\n{nz}\n"


def arc_normal(nz, ny=0):
    """Quarter arc r=5 (length 2.5*pi) on extrusion ``(0, ny, nz)``."""
    return ("0\nARC\n8\n0\n10\n10\n20\n10\n30\n0\n40\n5\n"
            f"210\n0\n220\n{ny}\n230\n{nz}\n50\n0\n51\n90\n")


def ellipse_normal(nz):
    """Full ellipse a=10, b=5 on extrusion ``(0, 0, nz)`` (the normal spans the minor axis)."""
    return ("0\nELLIPSE\n8\n0\n100\nAcDbEllipse\n10\n0\n20\n0\n30\n0\n"
            f"11\n10\n21\n0\n31\n0\n210\n0\n220\n0\n230\n{nz}\n"
            "40\n0.5\n41\n0\n42\n6.283185307179586\n")


def dxf(entities, blocks=""):
    block_section = f"0\nSECTION\n2\nBLOCKS\n{blocks}0\nENDSEC\n" if blocks else ""
    return HEADER + block_section + "0\nSECTION\n2\nENTITIES\n" + entities + "0\nENDSEC\n0\nEOF\n"


CASES = {
    "circle_nan_radius": LINES + "0\nCIRCLE\n8\n0\n10\n10\n20\n10\n30\n0\n40\nnan\n",
    "line_1e300": LINES + "0\nLINE\n8\n0\n10\n0\n20\n0\n30\n0\n11\n1e300\n21\n0\n31\n0\n",
    "lwpoly_nan_bulge": LINES + TRIANGLE_NAN,
    "lwpoly_inf_bulge_trailing": LINES + lwpoly([(0, 0, None), (5, 0, None), (5, 5, "inf")], False),
    "lwpoly_neg_inf_bulge": LINES + lwpoly([(0, 0, "-inf"), (5, 5, None)], False),
    # A stored Z that plan geometry never reads is still part of the entity: the probe counts
    # it invalid, so extraction must skip it too instead of measuring its XY (34.142 / 50).
    "polyline2d_nan_vertex_z": LINES + polyline2d("nan"),
    "polyline2d_inf_vertex_z_open": LINES + polyline2d("-inf", closed=False),
    "polyline2d_1e300_vertex_z": LINES + polyline2d("1e300"),
    "line_1e300_z": LINES + line_z("1e300"),
    "polyline3d_1e300_z": LINES + polyline3d("-1e300"),
    "leader_nan_z": LINES + leader("nan"),
    # A plan projection multiplies a conic's center Z by 0, so 1e300 used to be measured.
    "circle_1e300_center_z": LINES + "0\nCIRCLE\n8\n0\n10\n10\n20\n10\n30\n1e300\n40\n5\n",
    "arc_1e300_center_z": LINES + "0\nARC\n8\n0\n10\n10\n20\n10\n30\n-1e300\n40\n5\n50\n0\n51\n90\n",
    "ellipse_1e300_center_z": LINES + (
        "0\nELLIPSE\n8\n0\n100\nAcDbEllipse\n10\n0\n20\n0\n30\n1e300\n"
        "11\n10\n21\n0\n31\n0\n40\n0.5\n41\n0\n42\n6.283185307179586\n"),
    # A NaN/Inf extrusion names no OCS plane, and a NaN/Inf ellipse parameter names no sweep:
    # extraction always dropped them, but the probe called them valid, so they vanished from
    # every total while the result stayed ``exact`` with no degradation.
    "lwpoly_nan_normal": LINES + lwpoly_normal("nan"),
    "lwpoly_inf_normal_x": LINES + lwpoly_normal(1, nx="inf"),
    "polyline2d_neg_inf_normal": LINES + polyline2d_normal("-inf"),
    "ellipse_nan_start_parameter": LINES + ellipse_sweep("nan", 6.283185307179586),
    "ellipse_inf_end_parameter": LINES + ellipse_sweep(0, "inf"),
    # Conics follow the same normal rule as the polylines: a NaN/Inf extrusion used to be
    # replaced by +Z and measured there while an identical polyline normal was rejected.
    "circle_nan_normal": LINES + circle_normal("nan"),
    "circle_inf_normal_x": LINES + circle_normal(1, nx="inf"),
    "arc_neg_inf_normal_y": LINES + arc_normal(1, ny="-inf"),
    "arc_nan_normal": LINES + arc_normal("nan"),
    "ellipse_nan_normal": LINES + ellipse_normal("nan"),
    "ellipse_inf_normal": LINES + ellipse_normal("inf"),
}


def cli(*args):
    out = subprocess.run([common.cad_bin(), *map(str, args), "--json"], text=True,
                         capture_output=True, timeout=60, check=False)
    assert out.returncode == 0, out.stdout + out.stderr
    return json.loads(out.stdout)


def write(tmp_path, name, body):
    path = tmp_path / f"{name}.dxf"
    path.write_text(body)
    return path


def assert_invalid_degraded(path, count=1):
    tag = f"invalid_coordinates({count})"
    render = cli("render", path, "-o", path.with_suffix(".png"))
    assert render["degraded"] and tag in render["degraded_reasons"]
    measure = cli("measure", path)
    assert measure["probe"]["invalid_entities"] == count
    loops = cli("measure", path, "--loops")
    for out in (measure, loops):
        assert out["degraded"] is True, out
        assert tag in out["degraded_reasons"], out["degraded_reasons"]
        assert out["area_certainty"] != "exact"
        assert out["area_m2_unavailable_reason"] == "invalid_coordinates"
        assert out.get("total_net_area") is None
    audit = cli("audit", path)
    assert audit["degraded"] is True and audit["area_certainty"] != "exact"
    assert cli("query", path)["degraded"] is True
    return measure


@pytest.mark.parametrize("name", sorted(CASES))
def test_invalid_coordinates_degrade_every_scene_verb_like_render(tmp_path, name):
    measure = assert_invalid_degraded(write(tmp_path, name, dxf(CASES[name])))
    # The invalid entity contributes nothing: no chord of a NaN/Inf bulge, no area.
    assert measure["total_linear_length"] == pytest.approx(CLEAN_LENGTH)
    assert measure["invalid_entities_skipped"] >= 1


def test_nan_bulge_polyline_is_not_measured_as_its_chords(tmp_path):
    measure = cli("measure", write(tmp_path, "tri", dxf(LINES + TRIANGLE_NAN)))
    assert measure["total_linear_length"] == pytest.approx(CLEAN_LENGTH)  # not 184.142
    assert measure["total_closed_area"] in (None, 0, 0.0)  # not 50.0
    assert measure["invalid_entities_skipped"] == 1


def test_nested_nan_bulge_is_skipped_per_placement(tmp_path):
    blocks = ("0\nBLOCK\n8\n0\n2\nBAD\n70\n0\n10\n0\n20\n0\n30\n0\n3\nBAD\n"
              + TRIANGLE_NAN
              + "0\nLINE\n8\n0\n10\n0\n20\n0\n30\n0\n11\n2\n21\n0\n31\n0\n"
              + "0\nENDBLK\n8\n0\n")
    inserts = "".join(f"0\nINSERT\n8\n0\n2\nBAD\n10\n{x}\n20\n0\n30\n0\n" for x in (300, 600))
    measure = cli("measure", write(tmp_path, "nested", dxf(LINES + inserts, blocks)))
    assert measure["invalid_entities_skipped"] == 2
    assert measure["total_linear_length"] == pytest.approx(CLEAN_LENGTH + 2 * 2.0)
    assert measure["area_certainty"] != "exact" or measure["total_closed_area"] in (None, 0, 0.0)


@pytest.mark.parametrize("points, length", [
    # Near-chord bulge far from the origin and a bulge that is almost a full circle.
    ([(1e14, 1e14, "1e-12"), (1e14 + 3, 1e14 + 4, None)], 5.0),
    ([(0, 0, "-1"), (10, 0, None)], 5.0 * 3.141592653589793),
])
def test_defined_extreme_bulges_stay_exact(tmp_path, points, length):
    path = write(tmp_path, "ok", dxf(LINES + lwpoly(points, False)))
    measure = cli("measure", path)
    assert measure["probe"]["invalid_entities"] == 0
    assert not any(r.startswith("invalid_coordinates") for r in measure["degraded_reasons"])
    assert measure["invalid_entities_skipped"] == 0
    # Coordinates near 1e14 carry ~0.016 ulp.
    assert measure["total_linear_length"] == pytest.approx(CLEAN_LENGTH + length, abs=0.1)


@pytest.mark.parametrize("name, body, extra", [
    # A vertex Z that differs from the elevation, and Z right at the 1e15 safe ceiling.
    ("polyline2d_z7", polyline2d(7), 20 + 200 ** 0.5),
    ("polyline2d_z_ceiling", polyline2d("-1e15"), 20 + 200 ** 0.5),
    ("line_z_ceiling", line_z("1e15"), 50.0),
    ("polyline3d_z_ceiling", polyline3d("1e15"), 50.0),
    ("circle_z_ceiling", "0\nCIRCLE\n8\n0\n10\n10\n20\n10\n30\n-1e15\n40\n5\n", 10 * 3.141592653589793),
])
def test_defined_stored_z_extremes_stay_measured(tmp_path, name, body, extra):
    measure = cli("measure", write(tmp_path, name, dxf(LINES + body)))
    assert measure["probe"]["invalid_entities"] == 0
    assert not any(r.startswith("invalid_coordinates") for r in measure["degraded_reasons"])
    assert measure["invalid_entities_skipped"] == 0
    assert measure["total_linear_length"] == pytest.approx(CLEAN_LENGTH + extra)


TRIANGLE_PERIMETER = 20 + 200 ** 0.5
# Ramanujan's perimeter of the a=10, b=5 ellipse: half of it for a half sweep.
HALF_ELLIPSE = 3.141592653589793 * (45 - (35 * 25) ** 0.5) / 2


@pytest.mark.parametrize("name, body, extra", [
    # Only the extrusion's direction matters: flipped, huge and zero-length (+Z default).
    ("lwpoly_flipped_normal", lwpoly_normal(-1), TRIANGLE_PERIMETER),
    ("lwpoly_huge_normal", lwpoly_normal("1e300"), TRIANGLE_PERIMETER),
    ("lwpoly_zero_normal", lwpoly_normal(0), TRIANGLE_PERIMETER),
    ("polyline2d_flipped_normal", polyline2d_normal(-1), TRIANGLE_PERIMETER),
    ("circle_flipped_normal", circle_normal(-1), 10 * 3.141592653589793),
    ("circle_huge_normal", circle_normal("1e300"), 10 * 3.141592653589793),
    ("circle_zero_normal", circle_normal(0), 10 * 3.141592653589793),
    ("arc_flipped_normal", arc_normal(-1), 2.5 * 3.141592653589793),
    ("arc_huge_normal", arc_normal("-1e300"), 2.5 * 3.141592653589793),
    ("ellipse_flipped_normal", ellipse_normal(-1), 2 * HALF_ELLIPSE),
    ("ellipse_huge_normal", ellipse_normal("1e300"), 2 * HALF_ELLIPSE),
    # Wrap-around (start > end) and far-from-zero sweeps are defined half ellipses.
    ("ellipse_wraparound", ellipse_sweep(4.71238898038469, 1.5707963267948966), HALF_ELLIPSE),
    ("ellipse_far_parameters", ellipse_sweep(-628.3185307179587, -625.1769380643689),
     HALF_ELLIPSE),
])
def test_defined_normals_and_ellipse_sweeps_stay_measured(tmp_path, name, body, extra):
    measure = cli("measure", write(tmp_path, name, dxf(LINES + body)))
    assert measure["probe"]["invalid_entities"] == 0
    assert not any(r.startswith("invalid_coordinates") for r in measure["degraded_reasons"])
    assert measure["invalid_entities_skipped"] == 0
    assert measure["total_linear_length"] == pytest.approx(CLEAN_LENGTH + extra, rel=1e-6)


def test_clean_drawing_stays_exact(tmp_path):
    path = write(tmp_path, "clean", dxf(LINES))
    for out in (cli("measure", path), cli("measure", path, "--loops")):
        assert out["degraded"] is False and out["degraded_reasons"] == []
        assert out["area_certainty"] == "exact"
    assert cli("query", path)["degraded"] is False
