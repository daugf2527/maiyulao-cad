"""``measure --xlsx`` labels scaled quantities in the unit they are reported in (#1724).

``measure --unit m --scale 0.001`` multiplies every length by 0.001 and every area by 0.001^2 on a
millimetre drawing, so JSON reports metres and square metres. The Summary sheet's ``Unit / Scope``
column and the sheet subtitles used to keep the header unit (``Millimeters`` /
``Millimeters^2``), so ``Total Net Area`` read ``2 Millimeters^2`` right above
``Total Net Area (m2)`` reading ``2 m2``: a 1,000,000x contradiction in one delivery sheet.
"""

from __future__ import annotations

import json
import os
import re
import subprocess
import zipfile
from pathlib import Path
from xml.etree import ElementTree as ET

import pytest

ezdxf = pytest.importorskip("ezdxf")

REPO_ROOT = Path(__file__).resolve().parent.parent

_NS = {"m": "http://schemas.openxmlformats.org/spreadsheetml/2006/main"}
_LENGTH = "Total Linear Length"
_AREAS = ("Hatch Area", "Total Gross Area", "Total Net Area")


def _cli_bin() -> Path:
    env_bin = os.environ.get("MAIYULAO_CAD_BIN")
    if env_bin and Path(env_bin).is_file():
        return Path(env_bin)
    for profile in ("release", "debug"):
        cand = REPO_ROOT / "rust" / "cadpeek_rs" / "target" / profile / "maiyulao-cad"
        if cand.is_file():
            return cand
    pytest.skip("maiyulao-cad CLI binary not available")


def _room(path: Path) -> None:
    """A 1000 mm x 2000 mm closed room on a millimetre drawing."""
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4  # mm
    doc.modelspace().add_lwpolyline(
        [(0, 0), (1000, 0), (1000, 2000), (0, 2000)], close=True, dxfattribs={"layer": "WALL"}
    )
    doc.saveas(path)


def _measure(tmp_path: Path, *extra: str):
    dxf = tmp_path / "room.dxf"
    xlsx = tmp_path / "room.xlsx"
    _room(dxf)
    proc = subprocess.run(
        [str(_cli_bin()), "measure", str(dxf), *extra, "--xlsx", str(xlsx), "--json"],
        capture_output=True, text=True, timeout=120, check=False,
    )
    assert proc.returncode == 0, proc.stderr
    payload = json.loads(proc.stdout)
    data = payload.get("result", payload) if isinstance(payload, dict) else payload
    return data, xlsx


def _sheet_rows(xlsx: Path, sheet_name: str) -> dict[int, dict[str, object]]:
    """{row: {col: cached value}} of one sheet, read from the raw OOXML."""
    with zipfile.ZipFile(xlsx) as zf:
        wb = ET.fromstring(zf.read("xl/workbook.xml"))
        names = [s.get("name") for s in wb.find("m:sheets", _NS)]
        sheet = ET.fromstring(zf.read(f"xl/worksheets/sheet{names.index(sheet_name) + 1}.xml"))
        shared = []
        if "xl/sharedStrings.xml" in zf.namelist():
            sst = ET.fromstring(zf.read("xl/sharedStrings.xml"))
            shared = ["".join(t.text or "" for t in si.iter(f"{{{_NS['m']}}}t")) for si in sst]

    def value(c):
        v = c.find("m:v", _NS)
        if c.get("t") == "s":
            return shared[int(v.text)]
        if c.get("t") == "inlineStr":
            return "".join(t.text or "" for t in c.iter(f"{{{_NS['m']}}}t"))
        if v is None:
            return None
        return v.text if c.get("t") in ("str", "e", "b") else float(v.text)

    rows: dict[int, dict[str, object]] = {}
    for c in sheet.iter(f"{{{_NS['m']}}}c"):
        col, row = re.fullmatch(r"([A-Z]+)(\d+)", c.get("r")).groups()
        rows.setdefault(int(row), {})[col] = value(c)
    return rows


def _summary(xlsx: Path):
    """(subtitle, {metric: (value, unit)}) of the Summary sheet."""
    rows = _sheet_rows(xlsx, "Summary")
    header = next(r for r, cells in rows.items() if cells.get("A") == "Metric")
    unit_col = next(col for col, v in rows[header].items() if v == "Unit / Scope")
    value_col = next(col for col, v in rows[header].items() if v == "Value")
    subtitle = next(str(cells.get("A")) for cells in rows.values() if str(cells.get("A", "")).startswith("File:"))
    metrics = {
        cells["A"]: (cells.get(value_col), cells.get(unit_col))
        for r, cells in rows.items()
        if r > header and isinstance(cells.get("A"), str)
    }
    return subtitle, metrics


def _length_notes(xlsx: Path) -> str:
    """Notes cell of the Summary ``Total Linear Length`` row."""
    rows = _sheet_rows(xlsx, "Summary")
    header = next(r for r, cells in rows.items() if cells.get("A") == "Metric")
    notes_col = next(col for col, v in rows[header].items() if v == "Notes")
    return str(next(cells.get(notes_col) for r, cells in rows.items() if r > header and cells.get("A") == _LENGTH))


def test_1724_unit_and_scale_label_summary_in_metres(tmp_path: Path) -> None:
    data, xlsx = _measure(tmp_path, "--unit", "m", "--scale", "0.001")
    assert data["units"]["name"] == "Millimeters"
    assert data["measure_unit"] == "m"
    assert data["total_linear_length"] == pytest.approx(6.0)
    assert data["total_net_area"] == pytest.approx(2.0)

    subtitle, metrics = _summary(xlsx)
    value, unit = metrics[_LENGTH]
    assert value == pytest.approx(6.0)
    assert unit == "m", f"length labelled {unit!r}"
    for metric in ("Total Gross Area", "Total Net Area"):
        value, unit = metrics[metric]
        assert value == pytest.approx(2.0)
        assert unit == "m^2", f"{metric} labelled {unit!r}"
    assert metrics["Hatch Area"][1] == "m^2"
    # The neighbouring m2 row and the net area now agree on value and unit.
    m2_value, m2_unit = metrics["Total Net Area (m2)"]
    assert m2_unit == "m2" and m2_value == pytest.approx(metrics["Total Net Area"][0])
    for metric in (_LENGTH, *_AREAS):
        assert "Millimeters" not in str(metrics[metric][1]), (metric, metrics[metric])
    assert "Units: m (" in subtitle, subtitle
    assert _length_notes(xlsx) == "m"
    for sheet in ("Layers", "Blocks"):
        sheet_subtitles = [c.get("A") for c in _sheet_rows(xlsx, sheet).values() if str(c.get("A", "")).startswith("File:")]
        assert sheet_subtitles == [subtitle], (sheet, sheet_subtitles)


def test_1724_scale_without_unit_states_the_factor(tmp_path: Path) -> None:
    data, xlsx = _measure(tmp_path, "--scale", "0.001")
    assert data["total_linear_length"] == pytest.approx(6.0)
    _, metrics = _summary(xlsx)
    length_unit = str(metrics[_LENGTH][1])
    assert length_unit != "Millimeters" and "0.001" in length_unit, length_unit
    for metric in _AREAS:
        area_unit = str(metrics[metric][1])
        assert area_unit != "Millimeters^2" and "0.001" in area_unit and area_unit.endswith("^2"), area_unit
    # The length notes must not call scaled values plain drawing units (review on #1792).
    notes = _length_notes(xlsx)
    assert notes != "drawing units" and "0.001" in notes, notes


def test_1724_extreme_scale_label_stays_short(tmp_path: Path) -> None:
    """``{s}`` never uses exponent form; a legal tiny factor must not expand to 300+ digits."""
    _, xlsx = _measure(tmp_path, "--scale", "1e-300")
    subtitle, metrics = _summary(xlsx)
    for metric in (_LENGTH, *_AREAS):
        unit = str(metrics[metric][1])
        assert "1e-300" in unit and len(unit) < 40, (metric, unit)
    assert "1e-300" in subtitle and len(subtitle) < 250, subtitle
    assert "1e-300" in _length_notes(xlsx)


def test_1724_unscaled_measure_keeps_header_unit_labels(tmp_path: Path) -> None:
    data, xlsx = _measure(tmp_path)
    assert data["total_linear_length"] == pytest.approx(6000.0)
    subtitle, metrics = _summary(xlsx)
    assert metrics[_LENGTH][1] == "Millimeters"
    for metric in _AREAS:
        assert metrics[metric][1] == "Millimeters^2"
    assert re.search(r"Units: Millimeters \([^)]*\) \|", subtitle), subtitle
    assert _length_notes(xlsx) == "drawing units"
