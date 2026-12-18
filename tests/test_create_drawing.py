"""Executable creation recipe, including independent DXF validation."""
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import subprocess

import ezdxf
import pytest

import cadpeek

ROOT = Path(__file__).resolve().parents[1]
SAMPLE = ROOT / "examples" / "apartment.json"
CLI = os.environ.get("CAD_BIN", ROOT / "rust/cadpeek_rs/target/debug/maiyulao-cad")


def run(*args, stdin=None):
    cp = subprocess.run([CLI, *args], input=stdin, capture_output=True, text=True, timeout=30)
    assert cp.returncode == 0, (cp.stderr, cp.stdout)
    return json.loads(cp.stdout)


def test_editable_plan_round_trip(tmp_path):
    previews = []
    for ext in ("dxf", "dwg"):
        path = tmp_path / f"apartment.{ext}"
        result = run("annotate", "--create", SAMPLE, "-o", path, "--json")
        assert result["readback_verified"] and result["blocks_created"] == 3
        info = run("inspect", path, "--json")["inspect"]
        assert info["visible_entities"] == 96
        assert info["entity_types"]["INSERT"] == 13
        assert any(t["text"] == "卧室" for t in info["texts"])
        assert sorted(d["measured_cad"] for d in info["dims"]) == [3030, 4170, 4200, 5800, 7200, 10000]
        areas = run("measure", path, "--layer", "AREA", "--loops", "--json")
        assert areas["total_net_area_m2"] == 72 and areas["area_m2_confidence"] == "verified"
        preview = tmp_path / f"{ext}.png"
        run("render", path, "-o", preview, "--max-px", "800", "--json")
        previews.append(preview.read_bytes())
    assert previews[0] == previews[1]
    doc = ezdxf.readfile(tmp_path / "apartment.dxf")
    assert doc.units == 4
    assert len(doc.modelspace().query("DIMENSION")) == 6
    for dim in doc.modelspace().query("DIMENSION"):
        assert dim.get_measurement() == pytest.approx(dim.dxf.actual_measurement)
        assert doc.blocks[dim.dxf.geometry].query("MTEXT")
    assert doc.blocks["Door900"].query("ARC")
    audit = doc.audit()
    assert not audit.errors and not audit.fixes


def test_mcp_create_inline_and_conflicts(tmp_path):
    def request(args):
        return run("mcp", "--workspace", str(tmp_path), stdin=json.dumps({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "cad_annotate", "arguments": args},
        }) + "\n")["result"]

    schema = run("schema", "annotate")["drawing_schema"]
    assert schema["required"] == ["units"]
    assert schema["anyOf"] == [{"required": ["entities"]}, {"required": ["operations"]}]
    path = tmp_path / "new.dwg"
    args = {"out": str(path), "create": {"units": "m", "entities": [
        {"type": "circle", "center": [2, 2], "radius": 1.25},
    ]}}
    assert request(dict(args, file="old.dwg"))["isError"]
    assert not path.exists()
    assert not request(args)["isError"]
    assert cadpeek.extract_loops(path)["total_net_area"] == pytest.approx(4.90874, rel=1e-4)


@pytest.mark.parametrize("entity", [
    {"type": "rect", "from": [0, 1], "to": [0, 2]},
    {"type": "circle", "center": [0, 0], "radius": -1},
    {"type": "line", "layer": "missing", "from": [0, 0], "to": [2, 1]},
    {"type": "insert", "block": "missing", "at": [1, 2]},
    {"type": "text", "value": "unsafe\nvalue", "height": 2, "at": [1, 2]},
    {"type": "line", "from": [0, 0], "to": [10, 0], "bogus": 42},
    {"type": "arc", "center": [2, 1], "start_deg": 0, "end_deg": 360, "radius": 3},
])
def test_bad_specs_leave_no_output(tmp_path, entity):
    with pytest.raises(ValueError, match="InvalidArgs"):
        cadpeek.create_drawing({"units": "cm", "entities": [entity]}, tmp_path / "bad.dxf")
    assert not list(tmp_path.iterdir())


def test_concurrent_creators_cannot_overwrite(tmp_path):
    path = tmp_path / "target.dxf"

    def create(n):
        try:
            cadpeek.create_drawing({"units": "ft", "entities": [
                {"type": "line", "from": [0, 0], "to": [n, 1]},
            ]}, path)
            return n
        except (ValueError, RuntimeError) as err:
            assert "exists" in str(err).lower()
            return None

    with ThreadPoolExecutor(max_workers=4) as pool:
        winners = [n for n in pool.map(create, range(1, 9)) if n]
    assert winners == [ezdxf.readfile(path).modelspace()[0].dxf.end.x]
    assert list(tmp_path.iterdir()) == [path]


@pytest.mark.parametrize("ext", ["dwg", "dxf"])
@pytest.mark.parametrize("units", ["mm", "cm", "m", "in", "ft"])
def test_transform_and_dimension_without_explicit_height(tmp_path, ext, units):
    spec = {"units": units, "blocks": [{"name": "Edge", "entities": [
        {"type": "line", "from": [-1, 1], "to": [0, 0]},
    ]}], "entities": [
        {"type": "insert", "block": "Edge", "at": [1, 2], "scale": 2.5, "rotation_deg": -30},
        {"type": "dimension", "from": [0, 0], "to": [4, 0], "axis": "x", "offset": -1},
        {"type": "text", "value": "North", "at": [1, 2], "rotation_deg": 90, "height": .2},
        {"type": "arc", "start_deg": 350, "end_deg": 15, "radius": 2, "center": [2, 1]},
    ]}
    path = tmp_path / f"sample.{ext}"
    assert cadpeek.create_drawing(spec, path)["readback_verified"]
    spec["entities"][0]["scale"] = 1e-20
    with pytest.raises(ValueError, match="scale"):
        cadpeek.create_drawing(spec, tmp_path / f"invalid.{ext}")


def test_stdio_and_review_are_exclusive(tmp_path):
    spec = SAMPLE.read_text(encoding="utf-8")
    out = tmp_path / "source.dwg"
    assert run("annotate", "--create", "-", "-o", out, "--json", stdin=spec)["ok"]
    dest = tmp_path / "copy.dxf"
    cp = subprocess.run([CLI, "annotate", out, "--create", SAMPLE, "-o", dest],
                        capture_output=True, text=True, timeout=30)
    assert cp.returncode == 2 and not dest.exists()
