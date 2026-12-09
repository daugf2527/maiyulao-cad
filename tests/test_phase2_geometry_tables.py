# -*- coding: utf-8 -*-
"""Phase 2 TDD tests for cadpeek.geometry: blind-spot bbox, 3-pattern frames, O(N log N) rings, hybrid grid tables."""

from __future__ import annotations

import math
import time

import pytest

ezdxf = pytest.importorskip("ezdxf")
from ezdxf.math import Matrix44

from cadpeek.geometry import (
    analyze_circles_and_rings,
    compute_block_local_bboxes,
    compute_smart_bbox,
    detect_frames,
    entity_aci,
    entity_bbox_2d,
    entity_visible,
    extract_grid_tables,
    get_layer_states,
    ocs_pt_2d,
    rot_pt,
    silent_virtual_entities,
)


def _make_text_item(x: float, y: float, text: str, layer: str = "0", aci: int = 7, height: float = 3.5) -> dict:
    return {"x": x, "y": y, "text": text, "type": "TEXT", "layer": layer, "aci": aci, "height": height}


def test_helpers_visibility_and_transforms():
    doc = ezdxf.new()
    doc.layers.add("OFF_LY", color=1)
    doc.layers.get("OFF_LY").off()
    doc.layers.add("VIS_LY", color=3)

    msp = doc.modelspace()
    e_off = msp.add_line((0, 0), (10, 0), dxfattribs={"layer": "OFF_LY"})
    e_inv = msp.add_line((0, 0), (10, 0), dxfattribs={"layer": "VIS_LY", "invisible": 1})
    e_vis = msp.add_line((0, 0), (10, 0), dxfattribs={"layer": "VIS_LY", "color": 256})
    e_mir = msp.add_text("M", dxfattribs={"insert": (25.0, 40.0), "extrusion": (0, 0, -1)})

    states = get_layer_states(doc)
    assert states["OFF_LY"]["visible"] is False
    assert states["VIS_LY"]["visible"] is True
    assert entity_visible(e_off, states) is False
    assert entity_visible(e_inv, states) is False
    assert entity_visible(e_vis, states) is True
    assert entity_aci(e_vis, states) == 3

    wx, wy = ocs_pt_2d(e_mir, 25.0, 40.0)
    assert abs(wx - (-25.0)) < 1e-6
    assert abs(wy - 40.0) < 1e-6

    rot = Matrix44.z_rotate(math.pi / 2)
    rx, ry = rot_pt(10.0, 0.0, rot)
    assert abs(rx) < 1e-6 and abs(ry - 10.0) < 1e-6

    blk = doc.blocks.new("DUMMY")
    blk.add_line((0, 0), (5, 5))
    ins = msp.add_blockref("DUMMY", (10, 10))
    assert len(silent_virtual_entities(ins)) == 1


def test_compute_smart_bbox_spline_and_120_mirrored_inserts():
    doc = ezdxf.new()
    msp = doc.modelspace()

    # Add a SPLINE reaching y=400
    sp = msp.add_spline([(0, 0), (100, 400), (200, 100)])
    sp_box = entity_bbox_2d(sp)
    assert sp_box is not None
    assert sp_box[3] > 200.0  # ymax must reflect curve peak, not just endpoints

    # Add an ELLIPSE, SOLID, and HATCH and verify entity_bbox_2d supports all of them
    el = msp.add_ellipse((50, 50), major_axis=(30, 0), ratio=0.5)
    el_box = entity_bbox_2d(el)
    assert el_box is not None and el_box[2] >= 79.9 and el_box[0] <= 20.1

    sol = msp.add_solid([(0, 0), (20, 0), (20, 15), (0, 15)])
    sol_box = entity_bbox_2d(sol)
    assert sol_box == (0.0, 0.0, 20.0, 15.0)

    ht = msp.add_hatch()
    ht.paths.add_polyline_path([(10, 10), (40, 10), (40, 30), (10, 30)], is_closed=True)
    ht_box = entity_bbox_2d(ht)
    assert ht_box == (10.0, 10.0, 40.0, 30.0)

    # Create 120 block definitions and insert them across x=0..1190 (plus mirrored Z=-1 inserts)
    # In v3.0, vis_inserts[:80] truncated beyond index 80!
    for i in range(120):
        bname = f"MOD_{i}"
        blk = doc.blocks.new(bname)
        blk.add_line((0, 0), (10, 20))
        if i == 119:
            # Place 120th block with mirrored extrusion=(0,0,-1) at (1190, 0) -> WCS x in [-1200, -1190]
            # Wait: also keep a regular block at 1180 so neither is trimmed as single-point outlier
            msp.add_blockref(bname, (1190, 50), dxfattribs={"extrusion": (0, 0, -1)})
        else:
            msp.add_blockref(bname, (i * 10.0, 50))

    cache = compute_block_local_bboxes(doc)
    assert "MOD_119" in cache
    assert cache["MOD_119"] == (0.0, 0.0, 10.0, 20.0)

    # Check the 118th (normal) and 119th (mirrored) inserts directly
    states = get_layer_states(doc)
    inserts = [e for e in msp if e.dxftype() == "INSERT"]
    assert len(inserts) == 120
    b119 = entity_bbox_2d(inserts[119], doc=doc, block_bbox_cache=cache)
    assert b119 is not None
    # Mirrored Z=-1 at OCS (1190, 50) -> WCS x in [-1200, -1190], y in [50, 70]
    assert b119[0] <= -1199.9 and b119[2] >= -1190.1

    # Also test compute_smart_bbox with 120 normal blocks spanning 0..1200 (zero [:80] truncation)
    doc2 = ezdxf.new()
    msp2 = doc2.modelspace()
    for i in range(120):
        bname = f"B_{i}"
        blk = doc2.blocks.new(bname)
        blk.add_line((0, 0), (10, 10))
        msp2.add_blockref(bname, (i * 10.0, 0))
    # Plus one SPLINE and mirrored INSERT at x=1200
    msp2.add_spline([(0, 0), (600, 100), (1200, 0)])
    states2 = get_layer_states(doc2)
    bbox2, _ = compute_smart_bbox(doc2, msp2, states2)
    assert bbox2 is not None
    assert bbox2["xmax"] >= 1190.0  # Must NOT truncate at block #80 (x=800)


def test_detect_frames_all_three_patterns():
    pytest.importorskip("shapely")
    doc = ezdxf.new()
    msp = doc.modelspace()
    texts: list[dict] = []

    # Pattern A (rotated 30° LWPOLYLINE frame) at origin around (0, 0) size 400 x 300
    ang = math.radians(30.0)
    ca, sa = math.cos(ang), math.sin(ang)
    rect_local = [(0, 0), (400, 0), (400, 300), (0, 300)]
    rot_pts = [(x * ca - y * sa, x * sa + y * ca) for x, y in rect_local]
    msp.add_lwpolyline(rot_pts, close=True)
    # Put 4 texts inside rotated rectangle
    for lx, ly, txt in [(100, 100, "图名: 旋转图框"), (200, 150, "比例 1:100"), (150, 200, "设计说明"), (250, 120, "图号 A-01")]:
        tx, ty = lx * ca - ly * sa, lx * sa + ly * ca
        texts.append(_make_text_item(tx, ty, txt))

    # Pattern B (INSERT block-wrapped frame) at (1000, 0) size 420 x 297
    fblk = doc.blocks.new("A3_FRAME_BLK")
    fblk.add_lwpolyline([(0, 0), (420, 0), (420, 297), (0, 297)], close=True)
    # Inner double border inside block (should be deduplicated to outer frame)
    fblk.add_lwpolyline([(10, 10), (410, 10), (410, 287), (10, 287)], close=True)
    msp.add_blockref("A3_FRAME_BLK", (1000, 0))
    for lx, ly, txt in [(1050, 250, "块图框标题"), (1150, 150, "平面布置图"), (1250, 80, "审定: 李四")]:
        texts.append(_make_text_item(lx, ly, txt))

    # Pattern C (4 independent LINE segments frame) at (2000, 0) size 500 x 350
    msp.add_line((2000, 0), (2500, 0))
    msp.add_line((2500, 0), (2500, 350))
    msp.add_line((2500, 350), (2000, 350))
    msp.add_line((2000, 350), (2000, 0))
    # Plus inner title block 4-LINE rect (must be deduplicated into outer frame!)
    msp.add_line((2350, 0), (2500, 0))
    msp.add_line((2500, 0), (2500, 80))
    msp.add_line((2500, 80), (2350, 80))
    msp.add_line((2350, 80), (2350, 0))
    for lx, ly, txt in [(2100, 280, "散线图框"), (2200, 180, "结构详图"), (2400, 40, "图号 S-03"), (2420, 20, "日期 2026")]:
        texts.append(_make_text_item(lx, ly, txt))

    states = get_layer_states(doc)
    frames = detect_frames(doc, msp, states, texts)

    assert len(frames) == 3, f"Expected 3 frames (rotated, INSERT, 4-LINE), got {len(frames)}: {frames}"
    assert [f["index"] for f in frames] == [1, 2, 3]
    # Check rotated frame outer bbox
    rot_frame = min(frames, key=lambda f: f["xmin"])
    assert rot_frame["xmin"] < -140.0 and rot_frame["xmax"] > 340.0
    assert rot_frame["text_count"] == 4
    # Check INSERT frame
    ins_frame = [f for f in frames if 990 <= f["xmin"] <= 1010]
    assert len(ins_frame) == 1 and ins_frame[0]["text_count"] == 3
    # Check 4-LINE frame
    line_frame = [f for f in frames if 1990 <= f["xmin"] <= 2010]
    assert len(line_frame) == 1 and line_frame[0]["text_count"] == 4


def test_analyze_circles_and_rings_1200_circles():
    pytest.importorskip("shapely")
    doc = ezdxf.new()
    msp = doc.modelspace()

    # 1,195 background non-concentric circles spread out so total > 1,200
    for i in range(1195):
        cx = (i % 40) * 100.0 + 1000.0
        cy = (i // 40) * 100.0 + 1000.0
        msp.add_circle((cx, cy), radius=10.0)

    # Add 2 concentric ring centers (5 more circles -> 1,200 total!)
    for r in (50.0, 100.0, 150.0):
        msp.add_circle((0.0, 0.0), radius=r)
    for r in (40.0, 80.0):
        msp.add_circle((500.0, 0.0), radius=r)

    # Add leaf INSERT block instances along rings around (0, 0)
    bolt_blk = doc.blocks.new("BOLT")
    bolt_blk.add_circle((0, 0), radius=2.0)
    for k in range(6):
        a = k * (2 * math.pi / 6)
        msp.add_blockref("BOLT", (50.0 * math.cos(a), 50.0 * math.sin(a)))
    for k in range(8):
        a = k * (2 * math.pi / 8)
        msp.add_blockref("BOLT", (100.0 * math.cos(a), 100.0 * math.sin(a)))

    states = get_layer_states(doc)
    circles = [(float(e.dxf.center.x), float(e.dxf.center.y), float(e.dxf.radius)) for e in msp if e.dxftype() == "CIRCLE"]
    assert len(circles) == 1200

    t0 = time.perf_counter()
    concentric_groups, ring_block_counts = analyze_circles_and_rings(doc, msp, states, circles)
    elapsed = time.perf_counter() - t0

    assert elapsed < 2.0, f"Too slow: {elapsed:.2f}s"
    assert len(concentric_groups) == 2
    g0 = [g for g in concentric_groups if abs(g["center"][0]) < 1.0][0]
    assert g0["radii_cad"] == [50.0, 100.0, 150.0]

    assert len(ring_block_counts) == 1
    rb = ring_block_counts[0]
    assert rb["block"] == "BOLT"
    assert rb["rings"]["50.0"] == 6
    assert rb["rings"]["100.0"] == 8
    assert rb["total"] == 14


def test_extract_grid_tables_merged_header_and_chinese_cells():
    pytest.importorskip("shapely")
    doc = ezdxf.new()
    msp = doc.modelspace()

    # Build a pure LINE table:
    # X boundaries: 0, 100, 200, 300
    # Y boundaries: 0, 20, 40, 60, 80
    # Top row [60..80] is a MERGED header cell [0..300, 60..80] (no internal vertical lines!)
    for y in (0.0, 20.0, 40.0, 60.0, 80.0):
        msp.add_line((0.0, y), (300.0, y), dxfattribs={"layer": "TAB_LY"})

    # Outer left & right vertical lines span full height 0..80
    msp.add_line((0.0, 0.0), (0.0, 80.0), dxfattribs={"layer": "TAB_LY"})
    msp.add_line((300.0, 0.0), (300.0, 80.0), dxfattribs={"layer": "TAB_LY"})
    # Internal vertical lines ONLY span data rows 0..60
    msp.add_line((100.0, 0.0), (100.0, 60.0), dxfattribs={"layer": "TAB_LY"})
    msp.add_line((200.0, 0.0), (200.0, 60.0), dxfattribs={"layer": "TAB_LY"})

    texts = [
        _make_text_item(150.0, 70.0, "构件明细表"),
        _make_text_item(50.0, 50.0, "编号"),
        _make_text_item(150.0, 50.0, "名称"),
        _make_text_item(250.0, 50.0, "规格"),
        _make_text_item(50.0, 30.0, "KL-1"),
        _make_text_item(150.0, 30.0, "框架梁"),
        _make_text_item(250.0, 30.0, "300x600"),
        _make_text_item(50.0, 10.0, "KL-2"),
        _make_text_item(150.0, 10.0, "次梁"),
        _make_text_item(250.0, 10.0, "250x500"),
    ]

    states = get_layer_states(doc)
    tables = extract_grid_tables(doc, msp, states, texts)

    assert len(tables) == 1
    tbl = tables[0]
    assert tbl["source"] == "line_grid"
    assert tbl["layer"] == "TAB_LY"
    assert tbl["row_count"] == 4
    assert tbl["col_count"] == 3
    assert tbl["cell_count"] == 10  # 1 merged header + 9 data cells
    assert tbl["grid"][0][0] == "构件明细表"
    assert tbl["grid"][1] == ["编号", "名称", "规格"]
    assert tbl["grid"][2] == ["KL-1", "框架梁", "300x600"]
    assert tbl["grid"][3] == ["KL-2", "次梁", "250x500"]
    assert "框架梁" in tbl["rows"][2]

    # Test native_table_bboxes exclusion (IoU > 0.45)
    excluded = extract_grid_tables(doc, msp, states, texts, native_table_bboxes=[[0.0, 0.0, 300.0, 80.0]])
    assert excluded == []


def test_dimension_bbox_ucs_rotation_and_pdf_fallback():
    pymupdf = pytest.importorskip("pymupdf")

    doc = ezdxf.new()
    msp = doc.modelspace()
    dim = msp.add_linear_dim(base=(0, 30), p1=(0, 0), p2=(100, 0)).render()
    dim_box = entity_bbox_2d(dim.dimension, doc=doc)
    assert dim_box is not None
    assert dim_box[2] >= 99.9 and dim_box[3] >= 29.9

    # Test rot_mat 90 deg rotation on entity_bbox_2d
    rot90 = Matrix44.z_rotate(math.pi / 2)
    ln = msp.add_line((10, 0), (50, 0))
    rbox = entity_bbox_2d(ln, rot_mat=rot90)
    assert rbox is not None
    assert abs(rbox[0]) < 1e-6 and abs(rbox[1] - 10.0) < 1e-6 and abs(rbox[3] - 50.0) < 1e-6

    # Build an in-memory PDF with a 2x2 table to exercise lazy pymupdf fallback
    pdf_doc = pymupdf.open()
    page = pdf_doc.new_page(width=400, height=300)
    shape = page.new_shape()
    for x in (50, 150, 250):
        shape.draw_line((x, 50), (x, 110))
    for y in (50, 80, 110):
        shape.draw_line((50, y), (250, y))
    shape.finish(color=(0, 0, 0), width=1)
    shape.commit()
    page.insert_text((70, 70), "ColA")
    page.insert_text((170, 70), "ColB")
    page.insert_text((70, 100), "Val1")
    page.insert_text((170, 100), "Val2")
    pdf_bytes = pdf_doc.tobytes()
    pdf_doc.close()

    empty_doc = ezdxf.new()
    empty_msp = empty_doc.modelspace()
    states = get_layer_states(empty_doc)
    fb_tables = extract_grid_tables(empty_doc, empty_msp, states, [], pdf_bytes=pdf_bytes)
    assert len(fb_tables) == 1
    assert fb_tables[0]["source"] == "pdf_fallback"
    assert fb_tables[0]["row_count"] == 2 and fb_tables[0]["col_count"] >= 2
    joined = "\n".join(fb_tables[0]["rows"])
    for token in ("ColA", "ColB", "Val1", "Val2"):
        assert token in joined

    # Corrupted pdf_bytes must not raise
    assert extract_grid_tables(empty_doc, empty_msp, states, [], pdf_bytes=b"not-a-pdf") == []


def test_extract_grid_tables_ignores_outer_sheet_border_and_dense_contours():
    pytest.importorskip("shapely")
    doc = ezdxf.new()
    msp = doc.modelspace()

    # Outer sheet border [0..1000, 0..700] sharing bottom-right corner with title block!
    msp.add_lwpolyline([(0, 0), (1000, 0), (1000, 700), (0, 700)], close=True, dxfattribs={"layer": "BORDER"})
    # Corner title block [760..1000, 0..120] (3 cols x 3 rows) sharing right/bottom edges
    for y in (40.0, 80.0, 120.0):
        msp.add_line((760.0, y), (1000.0, y), dxfattribs={"layer": "TITLE"})
    for x in (760.0, 840.0, 920.0):
        msp.add_line((x, 0.0), (x, 120.0), dxfattribs={"layer": "TITLE"})

    # Dense 40-vertex contour polyline (must be skipped cleanly by _collect_ortho_segments)
    contour = [(50.0 + i * 10.0, 300.0 + (i % 2) * 5.0) for i in range(40)]
    msp.add_lwpolyline(contour, dxfattribs={"layer": "CONTOUR"})

    texts = [
        _make_text_item(120.0, 620.0, "说明: 本图采用2000国家大地坐标系"),
        _make_text_item(120.0, 580.0, "注2: 严禁将外图框说明吞入标题栏"),
        _make_text_item(800.0, 100.0, "图名"),
        _make_text_item(880.0, 100.0, "设计"),
        _make_text_item(960.0, 100.0, "校核"),
        _make_text_item(800.0, 60.0, "主厂房"),
        _make_text_item(880.0, 60.0, "张三"),
        _make_text_item(960.0, 60.0, "李四"),
        _make_text_item(800.0, 20.0, "图号"),
        _make_text_item(880.0, 20.0, "A-01"),
        _make_text_item(960.0, 20.0, "2026"),
    ]

    states = get_layer_states(doc)
    tables = extract_grid_tables(doc, msp, states, texts)
    assert len(tables) == 1
    tbl = tables[0]
    assert tbl["bbox"][0] >= 759.0 and tbl["bbox"][1] >= -1.0
    assert tbl["bbox"][2] <= 1001.0 and tbl["bbox"][3] <= 121.0
    joined = "\n".join(tbl["rows"])
    assert "主厂房" in joined and "张三" in joined
    assert "2000国家大地坐标系" not in joined


def test_compute_smart_bbox_trims_35pct_gap_hatch_speck_and_disabled_block_layers():
    doc = ezdxf.new()
    doc.layers.add("OFF_SUB", color=1).off()
    msp = doc.modelspace()

    # Main drawing dense geometry distributed across [0..100, 0..100] (>140 points so >94% are inside main frame)
    msp.add_lwpolyline([(0, 0), (100, 0), (100, 100), (0, 100)], close=True)
    for i in range(35):
        pos = 5.0 + i * 2.5
        msp.add_line((5.0, pos), (95.0, pos))
        msp.add_line((pos, 5.0), (pos, 95.0))

    # Block containing a visible rect in [10..90, 10..90] AND an outlier on disabled layer OFF_SUB + invisible outlier
    blk = doc.blocks.new("COMP_BLK")
    blk.add_lwpolyline([(10, 10), (90, 10), (90, 90), (10, 90)], close=True)
    blk.add_line((0, 0), (500, 500), dxfattribs={"layer": "OFF_SUB"})
    blk.add_line((0, 0), (-500, -500), dxfattribs={"invisible": 1})
    msp.add_blockref("COMP_BLK", (0, 0))

    # Stray 0.3-unit HATCH speck leaving ~35% empty gap at X=155..155.3 (gap=55, span=155.3 -> 35.4% gap!)
    speck = msp.add_hatch()
    speck.paths.add_polyline_path([(155.0, 50.0), (155.3, 50.0), (155.3, 50.3), (155.0, 50.3)], is_closed=True)

    states = get_layer_states(doc)
    blk_cache = compute_block_local_bboxes(doc, layer_states=states)
    assert blk_cache["COMP_BLK"] == (10.0, 10.0, 90.0, 90.0)

    bbox, _ = compute_smart_bbox(doc, msp, states)
    assert bbox is not None
    assert bbox["xmin"] == 0.0 and bbox["ymin"] == 0.0
    assert bbox["xmax"] == 100.0 and bbox["ymax"] == 100.0

