"""Issue #1710: ACAD_TABLE extents in inspect / native_tables / auto-framed render follow query.

``query`` (Scene IR) and ``rich_ir`` place an ``ACAD_TABLE`` with ``MergedTableLayout``: the
row flow direction comes from the table or its ``TABLESTYLE`` and the grid corners are projected
through the full placement matrix. ``inspect.bbox``, ``inspect.native_tables[].bbox`` and the
auto-framed ``render`` used to box the table without the document (always growing rows along
-Y) and to re-box a local AABB under a rotated INSERT, so a bottom-to-top table was framed over
empty space (all 6 cells cropped) and a rotated table inside a rotated block grew to 4.9x its area.
"""
from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parents[1]
# Serialized bbox bounds are rounded outward to 2 decimals for a ~100 unit extent.
TOL = 0.011


def _cli_bin() -> str:
    for key in ("MAIYULAO_CAD_BIN", "CAD_BIN", "CADPEEK_CLI_BIN"):
        val = os.environ.get(key)
        if val and Path(val).is_file():
            return val
    dbg = REPO / "rust/cadpeek_rs/target/debug/maiyulao-cad"
    if not dbg.is_file():
        pytest.skip("Build the CLI or set MAIYULAO_CAD_BIN")
    return str(dbg)


def _run_json(cwd: Path, *args: object) -> dict:
    cp = subprocess.run(
        [_cli_bin(), *map(str, args)], cwd=cwd, capture_output=True, text=True, timeout=60, check=False
    )
    assert cp.returncode == 0, f"CLI failed args={args}\nstdout={cp.stdout}\nstderr={cp.stderr}"
    return json.loads(cp.stdout)


def _dxf(pairs) -> str:
    return "\n".join(f"{c}\n{v}" for c, v in pairs) + "\n"


def _box(b) -> list[float]:
    if isinstance(b, dict):
        return [float(b[k]) for k in ("xmin", "ymin", "xmax", "ymax")]
    return [float(v) for v in b]


def _assert_box(label: str, got, want: list[float]) -> None:
    got = _box(got)
    assert all(abs(g - w) <= TOL for g, w in zip(got, want)), f"{label}: got {got}, want {want}"


HEADER = [(0, "SECTION"), (2, "HEADER"), (9, "$ACADVER"), (1, "AC1021"), (9, "$INSUNITS"), (70, 4), (0, "ENDSEC")]


def _cells(rows: int, cols: int):
    return [p for r in range(rows) for c in range(cols) for p in ((171, 1), (172, 0), (1, f"R{r}C{c}"))]


FLOW_UP = _dxf([
    *HEADER,
    (0, "SECTION"), (2, "OBJECTS"),
    (0, "DICTIONARY"), (5, "C"), (330, 0), (100, "AcDbDictionary"), (281, 1), (3, "ACAD_TABLESTYLE"), (350, 80),
    (0, "DICTIONARY"), (5, 80), (330, "C"), (100, "AcDbDictionary"), (281, 1), (3, "UpStyle"), (350, 81),
    (0, "TABLESTYLE"), (5, 81), (330, 80), (100, "AcDbTableStyle"), (280, 0), (3, "UpStyle"), (70, 1), (71, 0),
    (40, 0.06), (41, 0.06), (280, 0), (281, 0), (0, "ENDSEC"),
    (0, "SECTION"), (2, "ENTITIES"),
    (0, "ACAD_TABLE"), (5, 40), (8, 0), (100, "AcDbEntity"), (100, "AcDbBlockReference"),
    (10, 100.0), (20, 100.0), (30, 0.0),
    (100, "AcDbTable"), (280, 0), (342, 81), (11, 1.0), (21, 0.0), (31, 0.0), (91, 3), (92, 2),
    (141, 20.0), (141, 20.0), (141, 20.0), (142, 50.0), (142, 50.0),
    *_cells(3, 2),
    (0, "ENDSEC"), (0, "EOF"),
])

S = 0.7071067811865476
ROT_IN_ROT_INSERT = _dxf([
    *HEADER,
    (0, "SECTION"), (2, "BLOCKS"),
    (0, "BLOCK"), (5, 20), (8, 0), (2, "*Model_Space"), (70, 0), (10, 0), (20, 0), (30, 0), (3, "*Model_Space"),
    (1, ""), (0, "ENDBLK"), (5, 21), (8, 0),
    (0, "BLOCK"), (5, 30), (8, 0), (2, "TBL_BLK"), (70, 0), (10, 0), (20, 0), (30, 0), (3, "TBL_BLK"), (1, ""),
    (0, "ACAD_TABLE"), (5, 31), (8, 0), (100, "AcDbEntity"), (100, "AcDbBlockReference"), (10, 0), (20, 0), (30, 0),
    (100, "AcDbTable"), (280, 0), (11, S), (21, S), (31, 0), (91, 2), (92, 2),
    (141, 20.0), (141, 20.0), (142, 50.0), (142, 50.0),
    *_cells(2, 2),
    (0, "ENDBLK"), (5, 32), (8, 0), (0, "ENDSEC"),
    (0, "SECTION"), (2, "ENTITIES"),
    (0, "INSERT"), (5, 40), (8, 0), (2, "TBL_BLK"), (10, 100.0), (20, 100.0), (30, 0.0),
    (41, 1.0), (42, 1.0), (43, 1.0), (50, 45.0),
    (0, "ENDSEC"), (0, "EOF"),
])


def test_flow_up_table_extent_matches_query_and_auto_render_keeps_all_cells(tmp_path: Path) -> None:
    (tmp_path / "up.dxf").write_text(FLOW_UP, encoding="utf-8")
    want = [100.0, 100.0, 200.0, 160.0]
    query = _run_json(tmp_path, "query", "up.dxf", "--no-rotate", "--type", "ACAD_TABLE", "--json")
    _assert_box("query ACAD_TABLE", query["entities"][0]["bbox"], want)
    insp = _run_json(tmp_path, "inspect", "up.dxf", "--no-rotate", "--full", "--json")["inspect"]
    _assert_box("inspect.bbox", insp["bbox"], want)
    _assert_box("inspect.native_tables[0].bbox", insp["native_tables"][0]["bbox"], want)
    render = _run_json(
        tmp_path, "render", "up.dxf", "--no-rotate", "-o", "auto.png", "--labels-json", "auto.json", "--json"
    )
    _assert_box("render (auto) bbox", render["bbox"], want)
    labels = sorted(x["text"] for x in json.loads((tmp_path / "auto.json").read_text())["labels"])
    assert labels == sorted(f"R{r}C{c}" for r in range(3) for c in range(2)), labels


def test_rotated_table_in_rotated_insert_is_boxed_from_projected_corners(tmp_path: Path) -> None:
    (tmp_path / "rot.dxf").write_text(ROT_IN_ROT_INSERT, encoding="utf-8")
    # 100 x 40 table, net 90 deg: columns run +Y, rows (flowing down) run +X.
    want = [100.0, 100.0, 140.0, 200.0]
    query = _run_json(tmp_path, "query", "rot.dxf", "--no-rotate", "--type", "ACAD_TABLE", "--json")
    _assert_box("query ACAD_TABLE", query["entities"][0]["bbox"], want)
    insp = _run_json(tmp_path, "inspect", "rot.dxf", "--no-rotate", "--full", "--json")["inspect"]
    _assert_box("inspect.bbox", insp["bbox"], want)
    _assert_box("inspect.native_tables[0].bbox", insp["native_tables"][0]["bbox"], want)
    render = _run_json(tmp_path, "render", "rot.dxf", "--no-rotate", "-o", "rot.png", "--json")
    _assert_box("render (auto) bbox", render["bbox"], want)
