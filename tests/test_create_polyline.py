"""Native authoring and exact recovery of two-vertex curved loops."""
import json
import os
from pathlib import Path
import subprocess

import ezdxf
import pytest

ROOT = Path(__file__).resolve().parents[1]
CLI = os.environ.get("CAD_BIN", ROOT / "rust/cadpeek_rs/target/debug/maiyulao-cad")


def run(*args, stdin=None):
    cp = subprocess.run([CLI, *args], input=stdin, capture_output=True, text=True, timeout=30)
    assert cp.returncode == 0, (cp.stderr, cp.stdout)
    return json.loads(cp.stdout)


@pytest.mark.parametrize("ext", ["dxf", "dwg"])
@pytest.mark.parametrize("bulges", [[1, 1], [1, 0]])
def test_create_two_vertex_curved_loop(tmp_path, ext, bulges):
    path = tmp_path / f"loop.{ext}"
    points = [[0, 0], [20, 0]]
    spec = {"units": "mm", "entities": [
        {"type": "polyline", "points": points, "closed": True, "bulges": bulges},
    ]}
    assert run("annotate", "--create", "-", "-o", path, "--json",
               stdin=json.dumps(spec))["readback_verified"]
    row, = run("query", path, "--layout", "Model", "--type", "LWPOLYLINE", "--json")["entities"]
    source, = run("query", path, "--layout", "Model", "--source", row["handle_hex"],
                  "--json")["entities"]
    geometry = source["native"]["geometry"]
    expected = [[*xy, bulge] for xy, bulge in zip(points, bulges)]
    assert geometry["closed"] is True
    assert geometry["xy_bulge"] == expected
    if ext == "dxf":
        poly, = ezdxf.readfile(path).modelspace().query("LWPOLYLINE")
        assert poly.closed
        assert [list(record) for record in poly.get_points("xyb")] == expected


@pytest.mark.parametrize("bulges", [None, [0, 0], [1, -1]])
def test_retraced_two_vertex_loop_is_rejected(tmp_path, bulges):
    path = tmp_path / "retraced.dxf"
    poly = {"type": "polyline", "points": [[0, 0], [20, 0]], "closed": True}
    if bulges is not None:
        poly["bulges"] = bulges
    cp = subprocess.run([CLI, "annotate", "--create", "-", "-o", path, "--json"],
                        input=json.dumps({"units": "mm", "entities": [poly]}),
                        capture_output=True, text=True, timeout=30)
    assert cp.returncode == 2
    assert "invalid polyline vertices" in cp.stderr
    assert not path.exists()
