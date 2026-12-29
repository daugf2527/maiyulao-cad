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


def dxf(entities, blocks=""):
    block_section = f"0\nSECTION\n2\nBLOCKS\n{blocks}0\nENDSEC\n" if blocks else ""
    return HEADER + block_section + "0\nSECTION\n2\nENTITIES\n" + entities + "0\nENDSEC\n0\nEOF\n"


CASES = {
    "circle_nan_radius": LINES + "0\nCIRCLE\n8\n0\n10\n10\n20\n10\n30\n0\n40\nnan\n",
    "line_1e300": LINES + "0\nLINE\n8\n0\n10\n0\n20\n0\n30\n0\n11\n1e300\n21\n0\n31\n0\n",
    "lwpoly_nan_bulge": LINES + TRIANGLE_NAN,
    "lwpoly_inf_bulge_trailing": LINES + lwpoly([(0, 0, None), (5, 0, None), (5, 5, "inf")], False),
    "lwpoly_neg_inf_bulge": LINES + lwpoly([(0, 0, "-inf"), (5, 5, None)], False),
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


def test_clean_drawing_stays_exact(tmp_path):
    path = write(tmp_path, "clean", dxf(LINES))
    for out in (cli("measure", path), cli("measure", path, "--loops")):
        assert out["degraded"] is False and out["degraded_reasons"] == []
        assert out["area_certainty"] == "exact"
    assert cli("query", path)["degraded"] is False
