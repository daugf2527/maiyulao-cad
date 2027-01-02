"""Issue #1767: ``measure --symbols`` gives each field instance to one legend template.

Two legend rows share the same outer frame and circle and differ only in one stroke, so their
templates have equal complexity. The three field instances are all ``Type B``. ``Type A`` also
matches them, with a lower score. Cross-template resolution used to rank templates only by
complexity and then legend row, so with rows ``[Type A, Type B]`` the weaker ``Type A`` claims
were never evicted when ``Type B`` matched better, and the 3 instances were counted 6 times.
Both row orders must now report ``Type B: 3, Type A: 0`` and ``total_field_instances == 3``.
"""
from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path

import pytest

ezdxf = pytest.importorskip("ezdxf")

REPO = Path(__file__).resolve().parents[1]
FIELD_CENTERS = ((3500.0, 1000.0), (5000.0, 1000.0), (6500.0, 1000.0))


def _cli_bin() -> str:
    for key in ("MAIYULAO_CAD_BIN", "CAD_BIN", "CADPEEK_CLI_BIN"):
        val = os.environ.get(key)
        if val and Path(val).is_file():
            return val
    dbg = REPO / "rust/cadpeek_rs/target/debug/maiyulao-cad"
    if not dbg.is_file():
        pytest.skip("Build the CLI or set MAIYULAO_CAD_BIN")
    return str(dbg)


def _draw_symbol(msp, cx: float, cy: float, variant: str) -> None:
    attribs = {"layer": "SYM"}
    msp.add_lwpolyline(
        [(cx - 150, cy - 150), (cx + 150, cy - 150), (cx + 150, cy + 150), (cx - 150, cy + 150)],
        close=True,
        dxfattribs=attribs,
    )
    msp.add_lwpolyline(
        [(cx - 100, cy - 100), (cx + 100, cy - 100), (cx + 100, cy + 100), (cx - 100, cy + 100)],
        close=True,
        dxfattribs=attribs,
    )
    msp.add_circle((cx, cy), 75, dxfattribs=attribs)
    if variant == "A":
        msp.add_line((cx - 90, cy + 25), (cx + 90, cy + 25), dxfattribs=attribs)
    else:
        msp.add_line((cx - 90, cy - 90), (cx + 90, cy + 90), dxfattribs=attribs)


def _drawing(tmp_path: Path, name: str, rows: list[tuple[str, str]]) -> Path:
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4
    msp = doc.modelspace()
    for y in (0, 500, 1000, 1400):
        msp.add_line((0, y), (1800, y), dxfattribs={"layer": "TABLE"})
    for x in (0, 600, 1800):
        msp.add_line((x, 0), (x, 1400), dxfattribs={"layer": "TABLE"})
    msp.add_text("SYMBOL", dxfattribs={"height": 60, "layer": "TEXT"}).set_placement((150, 1180))
    msp.add_text("DESCRIPTION", dxfattribs={"height": 60, "layer": "TEXT"}).set_placement((800, 1180))
    for (variant, label), row_y in zip(rows, (750, 250)):
        _draw_symbol(msp, 300, row_y, variant)
        msp.add_text(label, dxfattribs={"height": 60, "layer": "TEXT"}).set_placement((700, row_y - 25))
    for fx, fy in FIELD_CENTERS:
        _draw_symbol(msp, fx, fy, "B")
    path = tmp_path / name
    doc.saveas(path)
    return path


def _measure_symbols(path: Path) -> dict:
    cp = subprocess.run(
        [_cli_bin(), "measure", str(path), "--symbols", "--json"],
        capture_output=True,
        text=True,
        timeout=120,
        check=False,
    )
    assert cp.returncode == 0, f"stdout={cp.stdout}\nstderr={cp.stderr}"
    return json.loads(cp.stdout)


@pytest.mark.parametrize(
    "rows",
    [
        [("A", "Type A"), ("B", "Type B")],
        [("B", "Type B"), ("A", "Type A")],
    ],
    ids=["rows_ab", "rows_ba"],
)
def test_equal_complexity_templates_do_not_double_count(tmp_path: Path, rows) -> None:
    res = _measure_symbols(_drawing(tmp_path, "legend.dxf", rows))
    by_label = {s["label"]: s for s in res["symbols"] if s.get("source") == "legend_table"}
    assert set(by_label) >= {"Type A", "Type B"}, res["symbols"]

    assert by_label["Type B"]["field_count"] == 3, by_label
    assert by_label["Type A"]["field_count"] == 0, by_label
    assert res["total_field_instances"] == 3, res["symbols"]

    centers = sorted(
        tuple(round(v) for v in m["center"]) for s in res["symbols"] for m in s.get("instances", [])
    )
    assert centers == sorted((round(x), round(y)) for x, y in FIELD_CENTERS), res["symbols"]
