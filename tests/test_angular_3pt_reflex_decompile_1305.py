"""A three-point angular dimension replays the sector its arc point is in (#1305).

Decompiled code used to carry only the arc radius, and replay put the arc on
the smaller sector: a 270° angle came back as 90°, with nothing in the loss
report. The DXF comes from ezdxf; group 10 is the arc point.
"""

import json
import math
import os
import re
from pathlib import Path
import subprocess

import pytest

ezdxf = pytest.importorskip("ezdxf")


def _binary():
    configured = os.environ.get("MAIYULAO_CAD_BIN")
    if configured:
        return str(Path(configured).resolve())
    target = Path(__file__).resolve().parents[1] / "rust" / "cadpeek_rs" / "target"
    for profile in ("debug", "release"):
        name = "maiyulao-cad.exe" if os.name == "nt" else "maiyulao-cad"
        native = target / profile / name
        if native.is_file():
            return str(native)
    pytest.skip("Build the CLI or set MAIYULAO_CAD_BIN")


def _eval(binary, workspace, code):
    out = subprocess.run(
        [binary, "eval", "--workspace", str(workspace), "--code", code, "--json"],
        capture_output=True, text=True, timeout=120,
    )
    payload = json.loads(out.stdout)
    assert payload.get("ok", True) is not False, payload
    return payload["result"]


def _at(deg, r=10.0):
    return (r * math.cos(math.radians(deg)), r * math.sin(math.radians(deg)))


def _angle(p):
    return math.atan2(p[1], p[0]) % math.tau


# The DIMSTYLE variables decompile compares with the Standard replay creates (#1260).
_SIZE_VARS = ("dimtxt", "dimscale", "dimasz", "dimexe", "dimexo", "dimcen", "dimgap", "dimzin", "dimdec", "dimadec")


def _replay_standard(binary, workspace, h=2.5):
    """The Standard dimension style `cad.Drawing({ dimension_height: h })` writes."""
    code = f'const d = new cad.Drawing({{ units: "mm", dimension_height: {h!r} }});\nd.line(0, 0, 1, 0);\nreturn d.save("std.dxf").ok;'
    assert _eval(binary, workspace, code) is True
    std = ezdxf.readfile(workspace / "std.dxf").dimstyles.get("Standard")
    return {k: std.dxf.get(k) for k in _SIZE_VARS}


def _source(tmp_path, binary, p1, p2, arc):
    # On ezdxf's own EZ_CURVED style, or a Standard replay draws at other
    # sizes, decompile counts DIMENSION_STYLE (#1260); this is about the sector,
    # so the source uses the Standard replay rebuilds.
    doc = ezdxf.new("R2010")
    std = doc.dimstyles.get("Standard")
    for k, v in _replay_standard(binary, tmp_path).items():
        std.dxf.set(k, v)
    dim = doc.modelspace().add_angular_dim_3p(base=arc, center=(0, 0), p1=p1, p2=p2, dimstyle="Standard")
    if arc != (0, 0):
        dim.render()
    dim.dimension.dxf.defpoint = (*arc, 0)
    doc.saveas(tmp_path / "source.dxf")


@pytest.mark.parametrize(
    ("p1", "p2", "arc", "degrees"),
    [
        ((0, 10), (10, 0), (-30, -30), 270),
        ((0, 10), (10, 0), (30, 30), 90),
        ((10, 0), (0, 10), (-30, -30), 270),
        (_at(350), _at(20), _at(180, 40), 330),
        (_at(350), _at(20), _at(5, 40), 30),
        (_at(0), _at(1), _at(180, 40), 359),
    ],
    ids=["reflex", "minor", "reflex-swapped-rays", "reflex-across-x", "minor-across-x", "near-full-turn"],
)
def test_angular_dimension_replays_the_sector_of_its_arc_point(tmp_path, p1, p2, arc, degrees):
    binary = _binary()
    _source(tmp_path, binary, p1, p2, arc)
    got = _eval(binary, tmp_path, 'return cad.open("source.dxf").decompile();')
    assert got["loss_report"]["skipped_count"] == 0, got["loss_report"]
    assert got["loss_report"]["lossy"] is False, got["loss_report"]
    angular = [line for line in got["code"].splitlines() if 'mode: "angular"' in line]
    assert len(angular) == 1 and "dim_line_point" in angular[0], angular
    assert _eval(binary, tmp_path, got["code"] + '\nreturn d.save("copy.dxf").ok;') is True

    (dim,) = ezdxf.readfile(tmp_path / "copy.dxf").modelspace().query("DIMENSION")
    sweep = math.radians(degrees)
    assert dim.dxf.actual_measurement == pytest.approx(sweep, abs=1e-9)
    assert tuple(dim.dxf.defpoint)[:2] == pytest.approx(arc, abs=1e-9)
    # Rays from the vertex (group 15): first (13) to second (14) counter-clockwise
    # is the measured sector, and the drawn arc stays inside it.
    start = _angle(dim.dxf.defpoint2)
    assert (_angle(dim.dxf.defpoint3) - start) % math.tau == pytest.approx(sweep, abs=1e-9)
    block = list(dim.get_geometry_block())
    arcs = [e for e in block if e.dxftype() == "ARC"]
    assert arcs
    # The block's text says the same sector as group 42 and the arc: 270, not 90.
    (text,) = [e.text for e in block if e.dxftype() == "MTEXT"]
    figure = re.match(r"(?:\\A1;)?(\d+(?:\.\d+)?)", text)
    assert figure and float(figure.group(1)) == pytest.approx(degrees, abs=1e-9), text
    for a in arcs:
        s, e = math.radians(a.dxf.start_angle), math.radians(a.dxf.end_angle)
        mid = s + ((e - s) % math.tau) / 2
        assert (mid - start) % math.tau < sweep, (degrees, a.dxf.start_angle, a.dxf.end_angle)


def test_angular_dimension_with_its_arc_point_on_the_vertex_is_reported_not_replayed(tmp_path):
    binary = _binary()
    _source(tmp_path, binary, (0, 10), (10, 0), (0, 0))
    got = _eval(binary, tmp_path, 'return cad.open("source.dxf").decompile();')
    assert got["loss_report"]["skipped_by_type"] == {"Dimension(unsupported)": 1}, got["loss_report"]
    assert 'mode: "angular"' not in got["code"]
