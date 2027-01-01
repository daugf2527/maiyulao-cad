# -*- coding: utf-8 -*-
"""Layers sheet ``Closed Area`` footer of ``measure --xlsx`` (#1193, #1281).

#1193: when net area is unavailable (here: an unresolved XREF), JSON reports
``total_closed_area: null`` and every ``by_layer[].closed_area: null``; the CSV leaves the column
empty. The XLSX Layers footer must say the same (a static ``unavailable`` label), never
``=SUM(...)`` cached as 0.

#1281: ``by_layer[].closed_area`` is each layer's *independent* area while ``total_closed_area`` is
the cross-layer union, so the column is not additive: an outline redrawn on two layers would be
summed twice, a room closed by walls on two layers belongs to no single layer. The footer labelled
``Total`` must be the drawing's area (a live reference to Summary's ``Total Net Area``), never a
``=SUM`` of the column.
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


def _same_outline_on_two_layers(path: Path) -> None:
    """The same 10 m x 10 m outline drawn on two layers: union 1e8 mm2, layer sum 2e8."""
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4  # mm
    msp = doc.modelspace()
    square = [(0, 0), (10000, 0), (10000, 10000), (0, 10000)]
    for layer in ("A", "B"):
        msp.add_lwpolyline(square, close=True, dxfattribs={"layer": layer})
    doc.saveas(path)


def _room_closed_across_layers(path: Path) -> None:
    """A 4 m x 3 m room whose walls sit on two layers: no single layer closes it."""
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4  # mm
    msp = doc.modelspace()
    msp.add_line((0, 0), (4000, 0), dxfattribs={"layer": "WALL-N"})
    msp.add_line((4000, 0), (4000, 3000), dxfattribs={"layer": "WALL-N"})
    msp.add_line((4000, 3000), (0, 3000), dxfattribs={"layer": "WALL-S"})
    msp.add_line((0, 3000), (0, 0), dxfattribs={"layer": "WALL-S"})
    doc.saveas(path)


def _measure(tmp_path: Path, *, missing_xref: bool = False, build=None, name: str | None = None):
    stem = name or ("degraded" if missing_xref else "clean")
    dxf = tmp_path / f"{stem}.dxf"
    xlsx = tmp_path / (dxf.stem + ".xlsx")
    if build is None:
        _two_squares(dxf, missing_xref=missing_xref)
    else:
        build(dxf)
    proc = subprocess.run(
        [str(_cli_bin()), "measure", str(dxf), "--xlsx", str(xlsx), "--json"],
        capture_output=True, text=True, timeout=120, check=False,
    )
    assert proc.returncode == 0, proc.stderr
    payload = json.loads(proc.stdout)
    data = payload.get("result", payload) if isinstance(payload, dict) else payload
    return data, xlsx


_NS = {"m": "http://schemas.openxmlformats.org/spreadsheetml/2006/main"}


def _sheet_grid(xlsx: Path, sheet_name: str):
    """{(row, col): (formula, cached)} of one sheet, read from the raw OOXML.

    ``cached`` is the value a non-recalculating reader shows (shared string, inline string or
    number); ``formula`` is ``None`` for a static cell.
    """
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

    grid = {}
    for c in sheet.iter(f"{{{_NS['m']}}}c"):
        col, row = re.fullmatch(r"([A-Z]+)(\d+)", c.get("r")).groups()
        f = c.find("m:f", _NS)
        grid[(int(row), col)] = (f.text if f is not None else None, value(c))
    return grid


def _layers_comments(xlsx: Path) -> dict[str, str]:
    """{cell_ref: comment_text} from any comment XML part in the workbook."""
    comments: dict[str, str] = {}
    with zipfile.ZipFile(xlsx) as zf:
        for name in zf.namelist():
            if not re.fullmatch(r"xl/comments\d+\.xml", name):
                continue
            root = ET.fromstring(zf.read(name))
            for c in root.iter(f"{{{_NS['m']}}}comment"):
                comments[c.get("ref")] = "".join(t.text or "" for t in c.iter(f"{{{_NS['m']}}}t"))
    return comments


def _layers_footer_meta(xlsx: Path):
    """(footer_row, area_col, certainty_col, grid) of the Layers sheet."""
    grid = _sheet_grid(xlsx, "Layers")
    header_row = next(r for (r, col), (_, v) in grid.items() if col == "A" and v == "Layer")
    area_col = next(col for (r, col), (_, v) in grid.items() if r == header_row and v == "Closed Area")
    cert_col = next(col for (r, col), (_, v) in grid.items() if r == header_row and v == "Area Certainty")
    footer_row = next(r for (r, col), (_, v) in grid.items() if col == "A" and v == "Total" and r > header_row)
    return footer_row, area_col, cert_col, grid


def test_unavailable_closed_area_footer_is_not_a_fabricated_zero(tmp_path: Path) -> None:
    data, xlsx = _measure(tmp_path, missing_xref=True)
    assert data["total_closed_area"] is None
    assert [l["closed_area"] for l in data["by_layer"]] == [None] * len(data["by_layer"])

    footer_row, area_col, cert_col, grid = _layers_footer_meta(xlsx)
    formula, cached = grid[(footer_row, area_col)]
    assert formula is None, f"footer is still a formula: {formula!r} (cached {cached!r})"
    assert not isinstance(cached, float), f"footer caches a number: {cached!r}"
    assert cached == "unavailable"
    assert grid[(footer_row, cert_col)][1] == "union (non-additive)"
    assert f"{area_col}{footer_row}" not in _layers_comments(xlsx)


def _summary_net_area_cell(xlsx: Path):
    """(``Summary!B<n>`` reference, cached value) of Summary's ``Total Net Area`` value cell."""
    grid = _sheet_grid(xlsx, "Summary")
    row = next(r for (r, col), (_, v) in grid.items() if col == "A" and v == "Total Net Area")
    return f"Summary!B{row}", grid[(row, "B")][1]


def _assert_footer_is_drawing_area(data, xlsx: Path) -> float:
    total = data["total_closed_area"]
    assert total is not None and total > 0
    assert data["total_net_area"] == pytest.approx(total)
    footer_row, area_col, cert_col, grid = _layers_footer_meta(xlsx)
    formula, cached = grid[(footer_row, area_col)]
    ref, summary_value = _summary_net_area_cell(xlsx)
    assert formula is not None and "SUM(" not in formula.upper(), f"footer sums the column: {formula!r}"
    assert formula.lstrip("=") == ref, f"footer must reference {ref}, got {formula!r}"
    assert cached == pytest.approx(total)
    assert cached == pytest.approx(summary_value)
    assert grid[(footer_row, cert_col)][1] == "union (non-additive)"
    expected_comment = (
        f"Drawing net area (={ref}), cross-layer union; "
        "per-layer closed areas are independent and non-additive."
    )
    comment = _layers_comments(xlsx).get(f"{area_col}{footer_row}", "")
    assert expected_comment in comment, f"missing footer comment: {comment!r}"
    return cached


def test_known_closed_area_footer_is_the_drawing_area(tmp_path: Path) -> None:
    # Positive: disjoint single-layer squares, where the layer sum happens to equal the union.
    data, xlsx = _measure(tmp_path, missing_xref=False)
    cached = _assert_footer_is_drawing_area(data, xlsx)
    assert cached == pytest.approx(sum(l["closed_area"] for l in data["by_layer"]))


def test_footer_does_not_double_count_an_outline_on_two_layers(tmp_path: Path) -> None:
    data, xlsx = _measure(tmp_path, build=_same_outline_on_two_layers, name="overlap")
    layer_areas = {l["layer"]: l["closed_area"] for l in data["by_layer"]}
    assert layer_areas == {"A": pytest.approx(1e8), "B": pytest.approx(1e8)}
    cached = _assert_footer_is_drawing_area(data, xlsx)
    assert cached == pytest.approx(1e8)
    assert cached != pytest.approx(sum(layer_areas.values()))


def test_footer_keeps_a_room_closed_across_layers(tmp_path: Path) -> None:
    data, xlsx = _measure(tmp_path, build=_room_closed_across_layers, name="split_room")
    assert all(l["closed_area"] == pytest.approx(0.0) for l in data["by_layer"])
    cached = _assert_footer_is_drawing_area(data, xlsx)
    assert cached == pytest.approx(4000 * 3000)


def test_additive_layer_footers_stay_live_sums(tmp_path: Path) -> None:
    data, xlsx = _measure(tmp_path, build=_same_outline_on_two_layers, name="overlap_counts")
    grid = _sheet_grid(xlsx, "Layers")
    footer_row = max(r for (r, col), (_, v) in grid.items() if col == "A" and v == "Total")
    first, last = footer_row - len(data["by_layer"]), footer_row - 1
    count_f, count_v = grid[(footer_row, "B")]
    length_f, length_v = grid[(footer_row, "C")]
    assert count_f == f"SUM(B{first}:B{last})"
    assert length_f == f"SUM(C{first}:C{last})"
    assert count_v == pytest.approx(sum(l["entity_count"] for l in data["by_layer"]))
    assert length_v == pytest.approx(sum(l["total_length"] for l in data["by_layer"]))
