# -*- coding: utf-8 -*-
"""Phase 4 TDD tests for cadpeek.stats and cadpeek.diff."""

from __future__ import annotations

import csv
import math
from pathlib import Path

import pytest

ezdxf = pytest.importorskip("ezdxf")
pymupdf = pytest.importorskip("pymupdf")
pytest.importorskip("PIL")
from PIL import Image

from cadpeek.core import extract_content
from cadpeek.diff import (
    _entity_fingerprint,
    _entity_props,
    diff_cad_docs,
    render_redline_pdf_and_jpg,
)
from cadpeek.geometry import analyze_geometry_and_colors, get_layer_states
from cadpeek.stats import compute_drawing_stats, export_stats_csv


def _add_block_with_attribs(doc, msp, name: str, pos: tuple[float, float], layer: str, attribs: dict[str, str]):
    if name not in doc.blocks:
        blk = doc.blocks.new(name)
        blk.add_circle((0, 0), 5.0)
        for idx, tag in enumerate(attribs):
            blk.add_attdef(tag, insert=(0, idx * 3.0), dxfattribs={"height": 2.5})
    ins = msp.add_blockref(name, pos, dxfattribs={"layer": layer})
    ins.add_auto_attribs(attribs)
    return ins


def test_stats_exact_geometry_blocks_filter_and_csv(tmp_path: Path):
    doc = ezdxf.new()
    doc.layers.add("WALL", color=1)
    doc.layers.add("PILLAR", color=3)
    doc.layers.add("HIDDEN_LY", color=8)
    doc.layers.get("HIDDEN_LY").off()
    msp = doc.modelspace()

    # Semicircle bulge=1.0 from (0,0) to (100,0): R=50, arc length = 50*pi
    msp.add_lwpolyline([(0, 0, 0, 0, 1.0), (100, 0, 0, 0, 0)], format="xyseb", dxfattribs={"layer": "WALL"})
    # Closed rectangle 20 x 10 on WALL: perimeter = 60, area = 200
    msp.add_lwpolyline([(200, 0), (220, 0), (220, 10), (200, 10)], close=True, dxfattribs={"layer": "WALL"})
    # Straight line len = 30 on WALL
    msp.add_line((300, 0), (330, 0), dxfattribs={"layer": "WALL"})
    # Circle R=10 on PILLAR: len = 20*pi, area = 100*pi
    msp.add_circle((50, 100), 10.0, dxfattribs={"layer": "PILLAR"})
    # Arc R=20, 90 deg on PILLAR: len = 10*pi
    msp.add_arc((150, 100), 20.0, 0.0, 90.0, dxfattribs={"layer": "PILLAR"})
    # Hatch 10 x 5 on PILLAR: area = 50
    ht = msp.add_hatch(dxfattribs={"layer": "PILLAR"})
    ht.paths.add_polyline_path([(300, 100), (310, 100), (310, 105), (300, 105)], is_closed=True)
    # Hidden line (must be ignored)
    msp.add_line((0, 0), (999, 0), dxfattribs={"layer": "HIDDEN_LY"})

    # Blocks with Chinese/rebar ATTRIBs
    _add_block_with_attribs(doc, msp, "BOLT_M16", (10, 200), "PILLAR", {"SPEC": r"\M+5B8D6\M+5B7F1%%13216", "CODE": "B-01"})
    _add_block_with_attribs(doc, msp, "BOLT_M16", (30, 200), "PILLAR", {"SPEC": "螺栓Ø16", "CODE": "B-02"})
    _add_block_with_attribs(doc, msp, "VALVE", (400, 200), "WALL", {"TAG": "V-101"})

    layer_states = get_layer_states(doc)
    content = {"tables": [{"source": "line_grid", "rows": ["A  |  B", "1  |  2"]}]}
    geom = {"ring_block_counts": [{"center": [50.0, 100.0], "block": "BOLT_M16", "rings": {"10.0": 2}, "total": 2}]}

    stats = compute_drawing_stats(doc, msp, layer_states, content, geom=geom)

    by_layer = {row["layer"]: row for row in stats["by_layer"]}
    assert set(by_layer.keys()) == {"WALL", "PILLAR"}
    assert "HIDDEN_LY" not in by_layer

    wall = by_layer["WALL"]
    expected_wall_len = 50.0 * math.pi + 60.0 + 30.0
    assert abs(wall["total_length"] - expected_wall_len) < 0.25
    assert abs(wall["closed_area"] - 200.0) < 1e-2

    pillar = by_layer["PILLAR"]
    expected_pillar_len = 20.0 * math.pi + 10.0 * math.pi
    expected_pillar_area = 100.0 * math.pi + 50.0
    assert abs(pillar["total_length"] - expected_pillar_len) < 0.05
    assert abs(pillar["closed_area"] - expected_pillar_area) < 0.05

    by_block = {b["block"]: b for b in stats["blocks"]["by_block"]}
    assert by_block["BOLT_M16"]["count"] == 2
    assert by_block["VALVE"]["count"] == 1
    assert any("Φ(Ⅲ)" in str(att.get("SPEC", "")) for att in by_block["BOLT_M16"]["sample_attribs"])

    assert stats["summary"]["tables_count"] == 1
    assert stats["summary"]["total_unique_blocks"] == 2
    assert stats["summary"]["ring_holes_summary"] == geom["ring_block_counts"]

    # Layer + bbox filtering
    wall_only = compute_drawing_stats(
        doc, msp, layer_states, content, geom=geom, layer_filter="WALL", region_bbox=(195, -5, 225, 15)
    )
    assert len(wall_only["by_layer"]) == 1
    assert wall_only["by_layer"][0]["layer"] == "WALL"
    assert abs(wall_only["by_layer"][0]["closed_area"] - 200.0) < 1e-2
    assert wall_only["blocks"]["by_block"] == []

    # UTF-8-SIG CSV export
    csv_paths = export_stats_csv(stats, tmp_path, prefix="phase4")
    blocks_csv = Path(csv_paths["blocks_csv"])
    layers_csv = Path(csv_paths["layers_csv"])
    assert blocks_csv.is_file() and layers_csv.is_file()
    assert blocks_csv.read_bytes().startswith(b"\xef\xbb\xbf")
    assert layers_csv.read_bytes().startswith(b"\xef\xbb\xbf")

    with open(blocks_csv, "r", encoding="utf-8-sig", newline="") as f:
        rows = list(csv.DictReader(f))
    assert any(r["block"] == "BOLT_M16" and int(r["count"]) == 2 for r in rows)


def _build_grid_table(msp, x0: float, y0: float, rows: list[list[str]], layer: str = "TBL"):
    col_w, row_h = 40.0, 15.0
    n_rows = len(rows)
    n_cols = len(rows[0])
    for r in range(n_rows + 1):
        y = y0 - r * row_h
        msp.add_line((x0, y), (x0 + n_cols * col_w, y), dxfattribs={"layer": layer})
    for c in range(n_cols + 1):
        x = x0 + c * col_w
        msp.add_line((x, y0), (x, y0 - n_rows * row_h), dxfattribs={"layer": layer})
    for r_idx, row in enumerate(rows):
        for c_idx, val in enumerate(row):
            if val:
                msp.add_text(
                    val,
                    dxfattribs={
                        "insert": (x0 + c_idx * col_w + 4.0, y0 - r_idx * row_h - 10.0),
                        "height": 3.5,
                        "layer": layer,
                    },
                )


def test_diff_tier1_handles_and_tier2_renumbered_saveas(tmp_path: Path):
    # Tier 1: handle-preserved edits
    doc_old = ezdxf.new()
    msp_old = doc_old.modelspace()
    l_unchanged = msp_old.add_line((0, 0), (100, 0), dxfattribs={"layer": "0", "color": 7})
    l_moved = msp_old.add_line((0, 20), (100, 20), dxfattribs={"layer": "0", "color": 7})
    t_mod = msp_old.add_text("C30", dxfattribs={"insert": (10, 40), "height": 5.0, "layer": "0"})
    l_del = msp_old.add_line((0, 60), (50, 60), dxfattribs={"layer": "0"})

    p_old = tmp_path / "t1_old.dxf"
    doc_old.saveas(p_old)

    doc_new = ezdxf.readfile(p_old)
    msp_new = doc_new.modelspace()
    doc_new.entitydb[l_moved.dxf.handle].dxf.end = (125, 20, 0)
    doc_new.entitydb[t_mod.dxf.handle].dxf.text = "C35"
    msp_new.delete_entity(doc_new.entitydb[l_del.dxf.handle])
    msp_new.add_circle((200, 50), 15.0, dxfattribs={"layer": "0", "color": 3})

    ls_old = get_layer_states(doc_old)
    ls_new = get_layer_states(doc_new)
    res_t1 = diff_cad_docs(doc_old, msp_old, ls_old, doc_new, msp_new, ls_new)

    assert res_t1["counts"]["unchanged"] == 1
    assert res_t1["counts"]["modified"] == 2
    assert res_t1["counts"]["removed"] == 1
    assert res_t1["counts"]["added"] == 1
    assert len(res_t1["change_clusters"]) >= 1

    # Tier 2: brand-new handles (SAVEAS / ODA handle renumbering simulation!)
    d_a = ezdxf.new()
    ma = d_a.modelspace()
    ma.add_line((0, 0), (100, 0), dxfattribs={"layer": "WALL"})
    ma.add_circle((50, 50), 12.0, dxfattribs={"layer": "WALL"})
    ma.add_text("OLD_NOTE", dxfattribs={"insert": (20, 80), "height": 4.0, "layer": "ANNO"})
    ma.add_line((300, 0), (350, 0), dxfattribs={"layer": "WALL"})  # removed in d_b
    ma.add_line((500, 0), (550, 0), dxfattribs={"layer": "IGN_LY"})  # ignored

    # Build d_b from scratch so every handle is completely different!
    d_b = ezdxf.new()
    mb = d_b.modelspace()
    # Burn 25 dummy handles in an unused block so handles definitely don't overlap
    dummy_blk = d_b.blocks.new("DUMMY_BURN")
    for i in range(25):
        dummy_blk.add_point((i, 0))
    mb.add_line((100, 0), (0, 0), dxfattribs={"layer": "WALL"})  # reversed endpoints, same line!
    mb.add_circle((50.1, 50.0), 14.0, dxfattribs={"layer": "WALL"})  # nudged within STRtree tol + radius changed
    mb.add_text("NEW_NOTE", dxfattribs={"insert": (20.1, 80.0), "height": 4.0, "layer": "ANNO"})  # same loc, changed text
    mb.add_circle((400, 40), 20.0, dxfattribs={"layer": "WALL"})  # added in d_b
    mb.add_line((500, 10), (550, 10), dxfattribs={"layer": "IGN_LY"})  # ignored

    # Verify handles actually differ for identical line
    h_a = [e.dxf.handle for e in ma if e.dxftype() == "LINE"][0]
    h_b = [e.dxf.handle for e in mb if e.dxftype() == "LINE"][0]
    assert h_a != h_b

    # Check _entity_fingerprint and _entity_props directly
    fp_a = _entity_fingerprint(list(ma)[0])
    fp_b = _entity_fingerprint(list(mb)[0])
    assert fp_a == fp_b
    props_t = _entity_props([e for e in mb if e.dxftype() == "TEXT"][0], get_layer_states(d_b))
    assert props_t["text"] == "NEW_NOTE"

    res_t2 = diff_cad_docs(
        d_a, ma, get_layer_states(d_a),
        d_b, mb, get_layer_states(d_b),
        tol=0.5,
        ignore_layers={"IGN_LY"},
    )
    assert res_t2["counts"]["unchanged"] == 1  # reversed WALL line matched!
    assert res_t2["counts"]["modified"] == 2   # nudged circle + changed text matched by STRtree!
    assert res_t2["counts"]["removed"] == 1    # (300,0)-(350,0)
    assert res_t2["counts"]["added"] == 1      # circle (400,40)
    assert len(res_t2["text_diffs"]["modified"]) == 1
    assert res_t2["text_diffs"]["modified"][0]["old_text"] == "OLD_NOTE"
    assert res_t2["text_diffs"]["modified"][0]["new_text"] == "NEW_NOTE"


def test_diff_semantic_tables_blocks_and_redline_render(tmp_path: Path):
    doc_old = ezdxf.new()
    msp_old = doc_old.modelspace()
    msp_old.add_line((0, 0), (300, 0), dxfattribs={"layer": "FRAME"})
    msp_old.add_line((300, 0), (300, 200), dxfattribs={"layer": "FRAME"})
    msp_old.add_line((0, 0), (0, 200), dxfattribs={"layer": "FRAME"})
    msp_old.add_line((0, 200), (300, 200), dxfattribs={"layer": "FRAME"})

    _build_grid_table(
        msp_old,
        20.0,
        160.0,
        [
            ["ITEM", "QTY", "MAT"],
            ["B1", "10", "Q235"],
            ["B2", "5", "Q345"],
        ],
    )
    _add_block_with_attribs(doc_old, msp_old, "HOLE", (220, 60), "STEEL", {"DIA": "20"})
    _add_block_with_attribs(doc_old, msp_old, "HOLE", (240, 60), "STEEL", {"DIA": "20"})
    msp_old.add_line((200, 100), (260, 100), dxfattribs={"layer": "STEEL"})

    doc_new = ezdxf.new()
    msp_new = doc_new.modelspace()
    msp_new.add_line((0, 0), (300, 0), dxfattribs={"layer": "FRAME"})
    msp_new.add_line((300, 0), (300, 200), dxfattribs={"layer": "FRAME"})
    msp_new.add_line((0, 0), (0, 200), dxfattribs={"layer": "FRAME"})
    msp_new.add_line((0, 200), (300, 200), dxfattribs={"layer": "FRAME"})

    _build_grid_table(
        msp_new,
        20.0,
        160.0,
        [
            ["ITEM", "QTY", "MAT"],
            ["B1", "12", "Q235"],  # QTY changed 10 -> 12
            ["B2", "5", "Q355"],   # MAT changed Q345 -> Q355
        ],
    )
    _add_block_with_attribs(doc_new, msp_new, "HOLE", (220, 60), "STEEL", {"DIA": "20"})
    _add_block_with_attribs(doc_new, msp_new, "HOLE", (240, 60), "STEEL", {"DIA": "20"})
    _add_block_with_attribs(doc_new, msp_new, "HOLE", (260, 60), "STEEL", {"DIA": "22"})  # +1 HOLE
    msp_new.add_circle((230, 120), 18.0, dxfattribs={"layer": "STEEL"})  # added circle

    ls_old = get_layer_states(doc_old)
    ls_new = get_layer_states(doc_new)
    c_old = extract_content(doc_old, msp_old, ls_old)
    c_new = extract_content(doc_new, msp_new, ls_new)
    g_old = analyze_geometry_and_colors(doc_old, msp_old, ls_old, c_old["texts"])
    g_new = analyze_geometry_and_colors(doc_new, msp_new, ls_new, c_new["texts"])

    diff_res = diff_cad_docs(
        doc_old, msp_old, ls_old,
        doc_new, msp_new, ls_new,
        content_old=c_old, content_new=c_new,
        geom_old=g_old, geom_new=g_new,
    )

    assert len(diff_res["table_diffs"]["modified_tables"]) == 1
    changed_cells = diff_res["table_diffs"]["modified_tables"][0]["changed_cells"]
    assert any(cc["old"] == "10" and cc["new"] == "12" for cc in changed_cells)
    assert any(cc["old"] == "Q345" and cc["new"] == "Q355" for cc in changed_cells)

    hole_delta = diff_res["block_deltas"]["counts"]["HOLE"]
    assert hole_delta == {"old": 2, "new": 3, "delta": 1}
    assert len(diff_res["change_clusters"]) >= 1

    out_pdf = tmp_path / "redline.pdf"
    out_jpg = tmp_path / "redline.jpg"
    rendered = render_redline_pdf_and_jpg(
        doc_old, msp_old, doc_new, msp_new, diff_res,
        out_pdf=out_pdf, out_jpg=out_jpg,
        smart_bbox=g_new["bbox"],
        max_px=1200, max_kb=150,
    )
    assert Path(rendered["pdf"]).is_file()
    assert Path(rendered["jpg"]).is_file()
    assert Path(rendered["jpg"]).stat().st_size <= 150 * 1024

    pdf = pymupdf.open(rendered["pdf"])
    try:
        ocg_names = {info["name"].upper() for info in pdf.get_ocgs().values()}
        assert "DIFF_REVCLOUD" in ocg_names
        assert "DIFF_ADDED" in ocg_names
        assert "DIFF_REMOVED" in ocg_names
        assert "DIFF_UNCHANGED" in ocg_names
        assert len(pdf[0].get_drawings()) > 0
    finally:
        pdf.close()

    with Image.open(rendered["jpg"]) as im:
        assert max(im.size) <= 1200


def test_stats_spline_ellipse_hatch_hole_and_ring_table_row_deltas(tmp_path: Path):
    doc = ezdxf.new()
    doc.layers.add("CURVE", color=4)
    msp = doc.modelspace()

    # Full ellipse a=20, b=10 -> area = pi*20*10 = 200*pi
    msp.add_ellipse((50, 50), major_axis=(20, 0), ratio=0.5, dxfattribs={"layer": "CURVE"})
    # Spline length > chord 100
    msp.add_spline([(0, 0), (50, 40), (100, 0)], dxfattribs={"layer": "CURVE"})
    # Hatch outer 20x20 (area=400) minus inner hole 10x10 (area=100) => 300
    ht = msp.add_hatch(dxfattribs={"layer": "CURVE"})
    ht.paths.add_polyline_path([(200, 0), (220, 0), (220, 20), (200, 20)], is_closed=True)
    ht.paths.add_polyline_path([(205, 5), (215, 5), (215, 15), (205, 15)], is_closed=True)

    st = compute_drawing_stats(doc, msp, get_layer_states(doc), content={})
    cur = st["by_layer"][0]
    assert cur["layer"] == "CURVE"
    assert abs(cur["closed_area"] - (200.0 * math.pi + 300.0)) < 0.01
    assert cur["total_length"] > 100.0

    # Ring hole deltas + table added_rows + zero-diff redline check
    c_old = {
        "texts": [],
        "tables": [{"source": "acad_table", "layer": "TBL", "bbox": [0, 0, 100, 50], "rows": ["A  |  1"]}],
    }
    c_new = {
        "texts": [],
        "tables": [{"source": "acad_table", "layer": "TBL", "bbox": [0, 0, 100, 50], "rows": ["A  |  1", "B  |  2"]}],
    }
    g_old = {"ring_block_counts": [{"center": [50.0, 50.0], "block": "BOLT", "rings": {"20.0": 8}, "total": 8}]}
    g_new = {"ring_block_counts": [{"center": [50.0, 50.0], "block": "BOLT", "rings": {"20.0": 12}, "total": 12}]}

    d_same = ezdxf.new()
    ms = d_same.modelspace()
    ms.add_line((0, 0), (50, 0))
    ls_same = get_layer_states(d_same)
    diff_same = diff_cad_docs(
        d_same, ms, ls_same, d_same, ms, ls_same,
        content_old=c_old, content_new=c_new, geom_old=g_old, geom_new=g_new,
    )
    assert diff_same["counts"] == {"unchanged": 1, "modified": 0, "added": 0, "removed": 0}
    assert diff_same["ring_hole_deltas"][0]["delta"] == 4
    assert len(diff_same["table_diffs"]["modified_tables"][0]["added_rows"]) == 1

    # Zero-change clusters still render cleanly
    out_zero = render_redline_pdf_and_jpg(
        d_same, ms, d_same, ms, diff_same,
        out_pdf=tmp_path / "zero.pdf", out_jpg=tmp_path / "zero.jpg",
    )
    assert out_zero["revcloud_count"] == 0
    assert Path(out_zero["pdf"]).is_file() and Path(out_zero["jpg"]).is_file()
