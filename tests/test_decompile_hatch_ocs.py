"""Decompiled HATCH code draws a mirrored (-Z) hatch where the scene does (#1101).

The DXF comes from ezdxf, written the way AutoCAD's MIRROR leaves a hatch: the
boundary in OCS and extrusion (0, 0, -1).
"""

import json
import os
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


def _scene(binary, drawing):
    out = subprocess.check_output(
        [binary, "query", str(drawing), "--layout", "Model", "--no-rotate", "--type", "HATCH",
         "--include-points", "--json"],
        timeout=120,
    )
    rows = [
        (e["bbox"], [(loop["role"], loop["area"]) for loop in e["hatch"]["boundary_loops"]])
        for e in json.loads(out)["entities"]
    ]
    return sorted(rows)


def _assert_same_scene(before, after, size):
    assert len(before) == len(after), (before, after)
    tol = 1e-9 * max(size, 1.0)
    for (bb, lb), (ba, la) in zip(before, after):
        assert ba == pytest.approx(bb, abs=tol), (bb, ba)
        assert [r for r, _ in la] == [r for r, _ in lb]
        assert [a for _, a in la] == pytest.approx([a for _, a in lb], rel=1e-9, abs=tol * tol)


def _shapes(target, k, ox, oy, extrusion):
    def p(x, y):
        return (ox + k * x, oy + k * y)

    attribs = {"extrusion": extrusion}
    h = target.add_hatch(color=1, dxfattribs=attribs)
    h.paths.add_polyline_path([(*p(0, 0), 0.5), (*p(10, 0), 0), (*p(10, 5), -0.3), (*p(0, 5), 0)],
                              is_closed=True, flags=1)
    h = target.add_hatch(color=2, dxfattribs=attribs)
    edges = h.paths.add_edge_path()
    edges.add_line(p(0, 10), p(10, 10))
    edges.add_arc(p(10, 15), 5 * k, -90, 90, ccw=True)
    edges.add_line(p(10, 20), p(0, 20))
    edges.add_arc(p(0, 15), 5 * k, 90, 270, ccw=True)
    h = target.add_hatch(color=3, dxfattribs=attribs)
    edges = h.paths.add_edge_path()
    edges.add_line(p(20, 0), p(20, 10))
    edges.add_arc(p(20, 5), 5 * k, 90, -90, ccw=False)
    h = target.add_hatch(color=4, dxfattribs=attribs)
    h.paths.add_edge_path().add_ellipse(p(40, 5), (6 * k, 3 * k), 0.5, 0, 360, ccw=False)
    h = target.add_hatch(color=5, dxfattribs=attribs)
    for x, y, size in ((0, 30, 100), (10, 40, 60), (20, 50, 30)):
        h.paths.add_polyline_path([p(x, y), p(x + size, y), p(x + size, y + size), p(x, y + size)],
                                  is_closed=True)


@pytest.mark.parametrize(("k", "ox", "oy"), [(1e-3, 0.05, 0.0), (1.0, 30.0, 0.0), (1e3, 1e6, -2e5)],
                         ids=["tiny", "unit", "large-far"])
def test_mirrored_hatches_replay_where_the_scene_draws_them(tmp_path, k, ox, oy):
    binary = _binary()
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    for extrusion in ((0, 0, 1), (0, 0, -1)):
        _shapes(msp, k, ox, oy, extrusion)
    # The same hatches inside a block, through a nested and a mirrored INSERT.
    cell = doc.blocks.new("CELL")
    _shapes(cell, k, ox, oy, (0, 0, -1))
    doc.blocks.new("OUTER").add_blockref("CELL", (100 * k, 0), dxfattribs={"rotation": 90})
    msp.add_blockref("OUTER", (0, 500 * k))
    msp.add_blockref("CELL", (0, 900 * k), dxfattribs={"extrusion": (0, 0, -1)})
    doc.saveas(tmp_path / "source.dxf")

    got = _eval(binary, tmp_path, 'return cad.open("source.dxf").decompile();')
    assert got["loss_report"]["skipped_count"] == 0, got["loss_report"]
    assert _eval(binary, tmp_path, got["code"] + '\nreturn d.save("copy.dxf").ok;') is True
    before = _scene(binary, tmp_path / "source.dxf")
    assert sum(1 for bbox, _ in before if bbox[2] < 0) >= 5
    _assert_same_scene(before, _scene(binary, tmp_path / "copy.dxf"), abs(ox) + 1000 * k)


def test_a_tilted_hatch_is_counted_as_skipped(tmp_path):
    binary = _binary()
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    for extrusion in ((0, 0.6, 0.8), (1, 0, 0)):
        msp.add_hatch(dxfattribs={"extrusion": extrusion}).paths.add_polyline_path(
            [(0, 0), (5, 0), (5, 5)], is_closed=True)
    msp.add_hatch(dxfattribs={"extrusion": (0, 0, -1)}).paths.add_polyline_path(
        [(0, 0), (5, 0), (5, 5)], is_closed=True)
    doc.saveas(tmp_path / "source.dxf")
    got = _eval(binary, tmp_path, 'return cad.open("source.dxf").decompile();')
    assert got["loss_report"]["skipped_by_type"] == {"Hatch(tilted_ocs)": 2}, got["loss_report"]
    hatches = [line for line in got["code"].splitlines() if ".hatch(" in line]
    assert len(hatches) == 1 and "[-5.0,5.0]" in hatches[0], hatches
