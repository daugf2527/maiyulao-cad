# -*- coding: utf-8 -*-
"""#1193: measure --xlsx must not fold withheld closed areas into a numeric Layers footer.

When net area is unavailable (here: an unresolved XREF), JSON reports ``total_closed_area: null``
and every ``by_layer[].closed_area: null``; the CSV leaves the column empty. The XLSX Layers
footer must say the same (a static ``unavailable`` label), never ``=SUM(...)`` cached as 0.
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


def _cli_bin() -> Path:
    env_bin = os.environ.get("MAIYULAO_CAD_BIN")
    if env_bin and Path(env_bin).is_file():
        return Path(env_bin)
    for profile in ("release", "debug"):
        cand = REPO_ROOT / "rust" / "cadpeek_rs" / "target" / profile / "maiyulao-cad"
        if cand.is_file():
            return cand
    pytest.skip("maiyulao-cad CLI binary not available")


def _two_squares(path: Path, *, missing_xref: bool) -> None:
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4  # mm
    msp = doc.modelspace()
    msp.add_lwpolyline([(0, 0), (1000, 0), (1000, 1000), (0, 1000)], close=True, dxfattribs={"layer": "B"})
    msp.add_lwpolyline([(2000, 0), (3000, 0), (3000, 1000), (2000, 1000)], close=True, dxfattribs={"layer": "C"})
    if missing_xref:
        doc.add_xref_def("missing_xref_1193.dxf", "XR")
        msp.add_blockref("XR", (0, 0))
    doc.saveas(path)


def _measure(tmp_path: Path, *, missing_xref: bool):
    dxf = tmp_path / ("degraded.dxf" if missing_xref else "clean.dxf")
    xlsx = tmp_path / (dxf.stem + ".xlsx")
    _two_squares(dxf, missing_xref=missing_xref)
    proc = subprocess.run(
        [str(_cli_bin()), "measure", str(dxf), "--xlsx", str(xlsx), "--json"],
        capture_output=True, text=True, timeout=120, check=False,
    )
    assert proc.returncode == 0, proc.stderr
    payload = json.loads(proc.stdout)
    data = payload.get("result", payload) if isinstance(payload, dict) else payload
    return data, xlsx


_NS = {"m": "http://schemas.openxmlformats.org/spreadsheetml/2006/main"}


def _layers_footer(xlsx: Path):
    """(formula, cached) of the Layers sheet's ``Closed Area`` footer, read from the raw OOXML.

    ``cached`` is the value a non-recalculating reader shows (shared string, inline string or
    number); ``formula`` is ``None`` for a static cell.
    """
    with zipfile.ZipFile(xlsx) as zf:
        wb = ET.fromstring(zf.read("xl/workbook.xml"))
        names = [s.get("name") for s in wb.find("m:sheets", _NS)]
        sheet = ET.fromstring(zf.read(f"xl/worksheets/sheet{names.index('Layers') + 1}.xml"))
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

    grid = {}
    for c in sheet.iter(f"{{{_NS['m']}}}c"):
        col, row = re.fullmatch(r"([A-Z]+)(\d+)", c.get("r")).groups()
        f = c.find("m:f", _NS)
        grid[(int(row), col)] = (f.text if f is not None else None, value(c))
    header_row = next(r for (r, col), (_, v) in grid.items() if col == "A" and v == "Layer")
    area_col = next(col for (r, col), (_, v) in grid.items() if r == header_row and v == "Closed Area")
    footer_row = next(r for (r, col), (_, v) in grid.items() if col == "A" and v == "Total" and r > header_row)
    return grid[(footer_row, area_col)]


def test_unavailable_closed_area_footer_is_not_a_fabricated_zero(tmp_path: Path) -> None:
    data, xlsx = _measure(tmp_path, missing_xref=True)
    assert data["total_closed_area"] is None
    assert [l["closed_area"] for l in data["by_layer"]] == [None] * len(data["by_layer"])

    formula, cached = _layers_footer(xlsx)
    assert formula is None, f"footer is still a formula: {formula!r} (cached {cached!r})"
    assert not isinstance(cached, float), f"footer caches a number: {cached!r}"
    assert cached == "unavailable"


def test_known_closed_area_footer_stays_a_live_sum(tmp_path: Path) -> None:
    data, xlsx = _measure(tmp_path, missing_xref=False)
    total = data["total_closed_area"]
    assert total is not None and total > 0
    formula, cached = _layers_footer(xlsx)
    assert isinstance(formula, str) and formula.upper().lstrip("=").startswith("SUM(")
    assert cached == pytest.approx(sum(l["closed_area"] for l in data["by_layer"]))
    assert cached == pytest.approx(total)
