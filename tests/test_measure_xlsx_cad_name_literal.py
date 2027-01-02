"""#1103: `measure --xlsx` writes formula-like CAD names as literal text, never as formulas.

Layer, block and attribute names come from the drawing, and a third-party or crafted DXF/DWG can
start them with `=`. The JSON keeps them verbatim and the CSV keeps them behind its #5.23
apostrophe guard; the workbook must store the same names as typed text cells, and a name such as
`={Foo}` (an unknown `{column}` placeholder to the generic exportXlsx spec) must not turn a
successful run into INVALID_ARGS.
"""
from __future__ import annotations

import json
import os
import re
import subprocess
import xml.etree.ElementTree as ET
import zipfile
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parent.parent
NS = {"m": "http://schemas.openxmlformats.org/spreadsheetml/2006/main"}

FORMULA_LIKE_LAYERS = [
    '=HYPERLINK("http://example.invalid/x","open")',
    "={Foo}",
    "={Layer}",
    "={{Layer}}",
    "=",
    "  =1+1",
    "={净高}*2",
    "+1",
    "@SUM(1+1)",
    "=" + "A" * 254,  # DXF symbol-table names stop at 255 characters
    "WALL",
]
INSERT_LAYER = "=1+1"
BLOCK_NAME = "=2*3"


def _cad_bin() -> str:
    env_bin = os.environ.get("MAIYULAO_CAD_BIN") or os.environ.get("CAD_BIN")
    if env_bin and Path(env_bin).exists():
        return env_bin
    for rel in (
        "rust/cadpeek_rs/target/debug/maiyulao-cad",
        "rust/cadpeek_rs/target/release/maiyulao-cad",
    ):
        cand = ROOT / rel
        if cand.exists():
            return str(cand)
    pytest.skip("maiyulao-cad binary not built")


def _line(layer: str, y: int) -> list[str]:
    return ["0", "LINE", "8", layer, "10", "0", "20", str(y), "11", "10", "21", str(y)]


def _write_dxf(path: Path, layers: list[str], with_block: bool) -> None:
    tags: list[str] = []
    if with_block:
        tags += [
            "0", "SECTION", "2", "BLOCKS",
            "0", "BLOCK", "8", "0", "2", BLOCK_NAME, "70", "2", "10", "0", "20", "0", "3", BLOCK_NAME,
            "0", "ATTDEF", "8", "0", "10", "0", "20", "0", "40", "1", "1", "x", "3", "p",
            "2", "=TAG", "70", "0",
            "0", "LINE", "8", "0", "10", "0", "20", "0", "11", "1", "21", "0",
            "0", "ENDBLK", "8", "0",
            "0", "ENDSEC",
        ]
    tags += ["0", "SECTION", "2", "ENTITIES"]
    for i, layer in enumerate(layers):
        tags += _line(layer, i * 10)
    if with_block:
        tags += [
            "0", "INSERT", "8", INSERT_LAYER, "66", "1", "2", BLOCK_NAME, "10", "5", "20", "5",
            "0", "ATTRIB", "8", INSERT_LAYER, "10", "5", "20", "5", "40", "1", "1", "=v",
            "2", "=TAG", "70", "0",
            "0", "SEQEND", "8", INSERT_LAYER,
        ]
    tags += ["0", "ENDSEC", "0", "EOF"]
    path.write_text("\n".join(tags) + "\n", encoding="utf-8")


def _measure(dxf: Path, *extra: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        [_cad_bin(), "measure", str(dxf), "--json", *extra],
        capture_output=True,
        text=True,
        check=False,
    )


def _sheet_cells(xlsx: Path, sheet_no: int) -> dict[str, tuple[str | None, str | None]]:
    """Map each cell ref to `(literal text or None, formula text or None)`."""
    with zipfile.ZipFile(xlsx) as zf:
        shared: list[str] = []
        if "xl/sharedStrings.xml" in zf.namelist():
            sst = ET.fromstring(zf.read("xl/sharedStrings.xml"))
            shared = ["".join(t.text or "" for t in si.iter(f"{{{NS['m']}}}t")) for si in sst.findall("m:si", NS)]
        root = ET.fromstring(zf.read(f"xl/worksheets/sheet{sheet_no}.xml"))
    cells: dict[str, tuple[str | None, str | None]] = {}
    for c in root.iter(f"{{{NS['m']}}}c"):
        f = c.find("m:f", NS)
        v = c.find("m:v", NS)
        text = None
        if c.get("t") == "s" and v is not None:
            text = shared[int(v.text)]
        elif c.get("t") == "inlineStr":
            text = "".join(t.text or "" for t in c.iter(f"{{{NS['m']}}}t"))
        cells[c.get("r")] = (text, f.text if f is not None else None)
    return cells


def _column(cells: dict[str, tuple[str | None, str | None]], col: str, rows: int) -> list[tuple[str | None, str | None]]:
    return [cells.get(f"{col}{r}", (None, None)) for r in range(4, 4 + rows)]


def test_1103_measure_xlsx_keeps_formula_like_cad_names_literal(tmp_path: Path) -> None:
    dxf = tmp_path / "formula_names.dxf"
    _write_dxf(dxf, FORMULA_LIKE_LAYERS, with_block=True)
    xlsx = tmp_path / "formula_names.xlsx"

    plain = _measure(dxf)
    assert plain.returncode == 0, plain.stderr
    proc = _measure(dxf, "--xlsx", str(xlsx))
    assert proc.returncode == 0, f"--xlsx changed the outcome: {proc.stdout}{proc.stderr}"
    out = json.loads(proc.stdout)
    assert out["ok"] is True
    assert out["by_layer"] == json.loads(plain.stdout)["by_layer"]

    json_layers = [row["layer"] for row in out["by_layer"]]
    assert set(FORMULA_LIKE_LAYERS) | {INSERT_LAYER} == set(json_layers)
    layers = _sheet_cells(xlsx, 2)
    assert _column(layers, "A", len(json_layers)) == [(name, None) for name in json_layers]

    blocks = _sheet_cells(xlsx, 3)
    assert [b["block"] for b in out["by_block"]] == [BLOCK_NAME]
    assert _column(blocks, "A", 1) == [(BLOCK_NAME, None)]
    assert _column(blocks, "D", 1) == [(INSERT_LAYER, None)]
    assert _column(blocks, "E", 1) == [("=TAG==v", None)]

    # The workbook's own live totals stay formulas: Layers/Blocks footers and Summary cross-sheet sums.
    # The Closed Area footer is the drawing's area, a live reference to Summary's Total Net Area
    # (#1281), or a static label when that area is unavailable; never a SUM of the layer column.
    layer_formulas = sorted(f for _, f in layers.values() if f)
    sums = [f for f in layer_formulas if f.startswith("SUM(")]
    assert len(sums) == 2 and all(re.fullmatch(r"SUM\(([BC])4:\1\d+\)", f) for f in sums), layer_formulas
    rest = [f for f in layer_formulas if f not in sums]
    assert len(rest) <= 1 and all(re.fullmatch(r"Summary!B\d+", f) for f in rest), layer_formulas
    block_formulas = sorted(f for _, f in blocks.values() if f)
    assert block_formulas == ["SUM(B4:B4)", "SUM(C4:C4)"]
    summary_formulas = {f for _, f in _sheet_cells(xlsx, 1).values() if f}
    assert any(f.startswith("SUM(Layers!B4:B") for f in summary_formulas), summary_formulas


@pytest.mark.parametrize("layer", ["={Foo}", "=", "={unclosed"])
def test_1103_measure_xlsx_unknown_placeholder_name_does_not_fail_run(tmp_path: Path, layer: str) -> None:
    dxf = tmp_path / "one_layer.dxf"
    _write_dxf(dxf, [layer], with_block=False)
    xlsx = tmp_path / "one_layer.xlsx"
    proc = _measure(dxf, "--xlsx", str(xlsx))
    assert proc.returncode == 0, proc.stdout + proc.stderr
    assert [row["layer"] for row in json.loads(proc.stdout)["by_layer"]] == [layer]
    assert _column(_sheet_cells(xlsx, 2), "A", 1) == [(layer, None)]
