"""#1216: three-point angular DIMENSION measures the ray sector that holds the arc location.

The two extension lines of a three-point angular dimension are rays from the vertex, so they
split the plane into exactly two sectors (minor and reflex). A dimension whose arc (DXF group 10)
sits in the reflex sector must report the reflex angle across ``query``, ``render`` and group 42,
instead of a <=180 degree sub-sector cut by the rays' backward extensions.
"""
from __future__ import annotations

import json
import math
import os
import re
import subprocess
from pathlib import Path

import ezdxf
import pytest

ROOT = Path(__file__).resolve().parent.parent


def _cad_bin() -> str:
    for var in ("MAIYULAO_CAD_BIN", "CADPEEK_CLI_BIN", "CAD_BIN"):
        env_bin = os.environ.get(var)
        if env_bin and Path(env_bin).exists():
            return env_bin
    for rel in (
        "rust/cadpeek_rs/target/debug/maiyulao-cad",
        "rust/cadpeek_rs/target/release/maiyulao-cad",
    ):
        cand = ROOT / rel
        if cand.exists():
            return str(cand)
    pytest.skip("maiyulao-cad CLI binary not built")


def _run(*args: str) -> str:
    proc = subprocess.run(
        [_cad_bin(), *args], capture_output=True, text=True, check=False, timeout=30
    )
    assert proc.returncode == 0, f"{args}: rc={proc.returncode}\n{proc.stderr}"
    return proc.stdout


def _polar(deg: float, r: float) -> tuple[float, float]:
    return (r * math.cos(math.radians(deg)), r * math.sin(math.radians(deg)))


# layer -> (arc location, first ray point, second ray point, expected degrees); vertex at origin.
CASES = {
    "REFLEX_UP_RIGHT": ((-5.0, -5.0), (0.0, 10.0), (10.0, 0.0), 270.0),
    "MINOR_RIGHT_UP": ((5.0, 5.0), (10.0, 0.0), (0.0, 10.0), 90.0),
    "SWAPPED_REFLEX": ((-5.0, -5.0), (10.0, 0.0), (0.0, 10.0), 270.0),
    "R60_ARC30": (_polar(30, 5), (10.0, 0.0), _polar(60, 10), 60.0),
    "R60_ARC150": (_polar(150, 5), (10.0, 0.0), _polar(60, 10), 300.0),
    "R60_ARC210": (_polar(210, 5), (10.0, 0.0), _polar(60, 10), 300.0),
    "R60_ARC270": (_polar(270, 5), (10.0, 0.0), _polar(60, 10), 300.0),
}


def _write(path: Path, cases: dict, stored_rad: dict | None = None) -> None:
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    for layer, (base, p1, p2, expected) in cases.items():
        dim = msp.add_angular_dim_3p(
            base=base, center=(0, 0), p1=p1, p2=p2, dxfattribs={"layer": layer}
        )
        stored = (stored_rad or {}).get(layer, math.radians(expected))
        dim.dimension.dxf.actual_measurement = stored
    doc.saveas(path)


def _query(path: Path) -> dict[str, dict]:
    out = json.loads(_run("query", str(path), "--type", "DIMENSION", "--json"))
    return {e["layer"]: e for e in out["entities"]}


def test_three_point_angular_reports_sector_holding_the_arc_1216(tmp_path: Path) -> None:
    path = tmp_path / "angular_3pt.dxf"
    _write(path, CASES)
    rows = _query(path)
    assert set(rows) == set(CASES)
    for layer, (_, _, _, expected) in CASES.items():
        row = rows[layer]
        assert row["length"] == pytest.approx(expected, abs=1e-9), (layer, row)
        assert row["text"] == f"{expected:g}", (layer, row)


def test_reflex_angular_is_not_a_minor_angle_echo_1216(tmp_path: Path) -> None:
    """Negative control: the reflex and minor dimensions on the same rays must differ."""
    path = tmp_path / "angular_pair.dxf"
    pair = {k: CASES[k] for k in ("REFLEX_UP_RIGHT", "MINOR_RIGHT_UP")}
    _write(path, pair)
    rows = _query(path)
    assert rows["REFLEX_UP_RIGHT"]["length"] != pytest.approx(rows["MINOR_RIGHT_UP"]["length"])
    assert rows["REFLEX_UP_RIGHT"]["length"] + rows["MINOR_RIGHT_UP"]["length"] == pytest.approx(
        360.0
    )


def test_geometry_not_stale_group_42_drives_the_value_1216(tmp_path: Path) -> None:
    """A stale group 42 (minor angle) must not override a reflex arc location."""
    path = tmp_path / "angular_stale42.dxf"
    case = {"REFLEX_UP_RIGHT": CASES["REFLEX_UP_RIGHT"]}
    _write(path, case, stored_rad={"REFLEX_UP_RIGHT": math.pi / 2})
    assert _query(path)["REFLEX_UP_RIGHT"]["length"] == pytest.approx(270.0, abs=1e-9)


def test_render_svg_label_shows_reflex_angle_1216(tmp_path: Path) -> None:
    path = tmp_path / "angular_render.dxf"
    _write(path, {"REFLEX_UP_RIGHT": CASES["REFLEX_UP_RIGHT"]})
    svg = tmp_path / "out.svg"
    _run("render", str(path), "--out", str(svg))
    labels = re.findall(r"<text[^>]*>([^<]*)</text>", svg.read_text(encoding="utf-8"))
    assert "270°" in labels, labels
    assert "90°" not in labels, labels
