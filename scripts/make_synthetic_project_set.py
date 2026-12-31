#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Generate a synthetic multi-sheet drawing set for project consistency checks.

Two variants are produced with ezdxf (model space only, $INSUNITS = 4):

- ``positive``: a sheet index (drawing catalog) page plus plan sheets carrying one
  instance of every project-level defect the checker reports (an index row without a
  provided sheet, a provided sheet missing from the index, an index title that differs
  from the title block, a project name that differs between title blocks, dangling
  sheet references with E2/E3 structural evidence) and distractor texts that must
  never be reported.
- ``clean``: the same sheets, fully consistent, which must yield zero findings.

``build_project_set`` returns the ground truth derived from the construction itself,
so the drawings and the oracle cannot drift apart. Output bytes are deterministic.

Every project, company and person name in this file is fictitious.
"""

from __future__ import annotations

import argparse
from pathlib import Path

import ezdxf

SHEET_W = 841.0
SHEET_H = 594.0
TEXT_H = 3.5

PROJECT = "Lakeview Civic Center"
PROJECT_VARIANT = "Lakeview Civic Centre"
COMPANY = "Example Design Studio"

# Title block (block "TB") geometry, local coordinates; inserted at the lower right corner.
TB_W = 180.0
TB_H = 40.0
TB_ROWS = ("COMPANY", "PROJECT", "TITLE", "DRAWING_NO")
TB_LABELS = {
    "COMPANY": "COMPANY",
    "PROJECT": "PROJECT",
    "TITLE": "DRAWING TITLE",
    "DRAWING_NO": "DRAWING NO.",
}


def _new_doc() -> ezdxf.document.Drawing:
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4  # millimeters
    _define_title_block(doc)
    _define_callout(doc)
    return doc


def _define_title_block(doc: ezdxf.document.Drawing) -> None:
    blk = doc.blocks.new(name="TB")
    blk.add_lwpolyline([(0, 0), (TB_W, 0), (TB_W, TB_H), (0, TB_H)], close=True)
    row_h = TB_H / len(TB_ROWS)
    label_w = 45.0
    blk.add_line((label_w, 0), (label_w, TB_H))
    for i in range(1, len(TB_ROWS)):
        blk.add_line((0, i * row_h), (TB_W, i * row_h))
    # Rows from top to bottom.
    for i, tag in enumerate(TB_ROWS):
        y = TB_H - (i + 1) * row_h + (row_h - TEXT_H) / 2
        blk.add_text(TB_LABELS[tag], height=TEXT_H * 0.7, dxfattribs={"insert": (2.0, y)})
        blk.add_attdef(tag, insert=(label_w + 2.0, y), text="", dxfattribs={"height": TEXT_H, "prompt": TB_LABELS[tag]})


def _define_callout(doc: ezdxf.document.Drawing) -> None:
    blk = doc.blocks.new(name="CALLOUT")
    r = 6.0
    blk.add_circle((0, 0), r)
    blk.add_line((-r, 0), (r, 0))
    blk.add_attdef("NUM", insert=(-1.0, 1.0), text="", dxfattribs={"height": TEXT_H * 0.7})
    blk.add_attdef("SHEET", insert=(-4.0, -4.0), text="", dxfattribs={"height": TEXT_H * 0.7})


def _add_sheet_frame(doc: ezdxf.document.Drawing, values: dict[str, str]) -> None:
    # A single closed border: a nested inner frame would add full-width horizontal rules
    # that table detection may read as an open three-line table spanning the whole sheet.
    msp = doc.modelspace()
    msp.add_lwpolyline([(0, 0), (SHEET_W, 0), (SHEET_W, SHEET_H), (0, SHEET_H)], close=True)
    margin = 10.0
    tb = msp.add_blockref("TB", (SHEET_W - margin - TB_W, margin))
    tb.add_auto_attribs(values)


def _add_text(doc: ezdxf.document.Drawing, text: str, x: float, y: float, height: float = TEXT_H) -> None:
    doc.modelspace().add_text(text, height=height, dxfattribs={"insert": (x, y)})


def _add_callout(doc: ezdxf.document.Drawing, num: str, sheet: str, x: float, y: float) -> None:
    ref = doc.modelspace().add_blockref("CALLOUT", (x, y))
    ref.add_auto_attribs({"NUM": num, "SHEET": sheet})


def _add_index_table(doc: ezdxf.document.Drawing, rows: list[tuple[str, str]]) -> None:
    """Line-grid table with a header row; TEXT cells, one per grid cell."""
    msp = doc.modelspace()
    x0, y_top = 60.0, 520.0
    col_w = (40.0, 140.0)
    row_h = 10.0
    all_rows = [("NO.", "TITLE"), *rows]
    n = len(all_rows)
    xs = [x0, x0 + col_w[0], x0 + col_w[0] + col_w[1]]
    y_bottom = y_top - n * row_h
    for x in xs:
        msp.add_line((x, y_bottom), (x, y_top))
    for i in range(n + 1):
        y = y_top - i * row_h
        msp.add_line((xs[0], y), (xs[-1], y))
    for i, (no, title) in enumerate(all_rows):
        y = y_top - (i + 1) * row_h + (row_h - TEXT_H) / 2
        msp.add_text(no, height=TEXT_H, dxfattribs={"insert": (xs[0] + 2.0, y)})
        msp.add_text(title, height=TEXT_H, dxfattribs={"insert": (xs[1] + 2.0, y)})


def _title_values(drawing_no: str, title: str, project: str) -> dict[str, str]:
    return {"DRAWING_NO": drawing_no, "TITLE": title, "PROJECT": project, "COMPANY": COMPANY}


def _add_distractors(doc: ezdxf.document.Drawing) -> None:
    # Room numbers, a scale, a short partial token and a level tag: none is a reference.
    _add_text(doc, "101", 120.0, 300.0)
    _add_text(doc, "102", 220.0, 300.0)
    _add_text(doc, "1/100", 120.0, 120.0)
    _add_text(doc, "A-10", 320.0, 300.0)
    _add_text(doc, "B1", 420.0, 300.0)


def build_project_set(out_dir: Path, variant: str = "positive") -> dict:
    """Write the DXF files of ``variant`` into ``out_dir`` and return the ground truth."""
    if variant not in ("positive", "clean"):
        raise ValueError(f"unknown variant: {variant!r}")
    ezdxf.options.write_fixed_meta_data_for_testing = True
    out_dir = Path(out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    positive = variant == "positive"

    if positive:
        index_rows = [
            ("G-001", "SHEET INDEX"),
            ("A-101", "GROUND FLOOR PLAN"),
            ("A-102", "FIRST FLOOR PLAN"),
            ("A-103", "ROOF PLAN"),
            ("A-104", "SECTIONS"),
        ]
    else:
        index_rows = [
            ("G-001", "SHEET INDEX"),
            ("A-101", "GROUND FLOOR PLAN"),
            ("A-102", "LEVEL 1 PLAN"),
            ("A-103", "ROOF PLAN"),
            ("A-201", "ELEVATIONS"),
        ]

    doc = _new_doc()
    _add_sheet_frame(doc, _title_values("G-001", "SHEET INDEX", PROJECT))
    _add_index_table(doc, index_rows)
    doc.saveas(out_dir / "00_index.dxf")

    doc = _new_doc()
    _add_sheet_frame(doc, _title_values("A-101", "GROUND FLOOR PLAN", PROJECT))
    _add_text(doc, "3/A-102", 200.0, 400.0)
    if positive:
        _add_text(doc, "5/A-301", 300.0, 400.0)
        _add_text(doc, "2/A-104", 400.0, 400.0)
        _add_callout(doc, "7", "A-309", 500.0, 400.0)
    else:
        _add_callout(doc, "7", "A-103", 500.0, 400.0)
    _add_distractors(doc)
    _add_text(doc, "A-103", 600.0, 300.0)
    doc.saveas(out_dir / "10_a101.dxf")

    doc = _new_doc()
    _add_sheet_frame(doc, _title_values("A-102", "LEVEL 1 PLAN", PROJECT))
    doc.saveas(out_dir / "11_a102.dxf")

    doc = _new_doc()
    _add_sheet_frame(doc, _title_values("A-103", "ROOF PLAN", PROJECT_VARIANT if positive else PROJECT))
    doc.saveas(out_dir / "12_a103.dxf")

    doc = _new_doc()
    _add_sheet_frame(doc, _title_values("A-201", "ELEVATIONS", PROJECT))
    doc.saveas(out_dir / "20_a201.dxf")

    if positive:
        findings = [
            ["index_listed_not_provided", "A-104"],
            ["provided_not_indexed", "A-201"],
            ["index_title_mismatch", "A-102"],
            ["titleblock_field_values_differ", "project"],
        ]
        dangling_refs = [
            ["A-301", "E3", "dangling_not_indexed"],
            ["A-104", "E3", "dangling_indexed_not_provided"],
            ["A-309", "E2", "dangling_not_indexed"],
        ]
    else:
        findings = []
        dangling_refs = []
    return {
        "findings": findings,
        "dangling_refs": dangling_refs,
        "explicit_drawing_nos": ["G-001", "A-101", "A-102", "A-103", "A-201"],
    }


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("out_dir", type=Path, help="output directory for the DXF files")
    parser.add_argument("--variant", choices=("positive", "clean"), default="positive")
    args = parser.parse_args()
    build_project_set(args.out_dir, args.variant)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
