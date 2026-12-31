#!/usr/bin/env python3
"""Generate 6 sanitized, deterministic synthetic dirty-CAD DXF fixtures for
maiyulao-cad's 2D semantic takeoff benchmark (Tier 3a, see Issue #209).

Every fixture isolates a real-world engineering failure mode with exact
analytical ground truth, zero private project data, and MIT licensing.
"""

from __future__ import annotations

import json
import math
from pathlib import Path

import ezdxf

REPO_ROOT = Path(__file__).resolve().parents[2]
OUT_DIR = REPO_ROOT / "tests" / "fixtures" / "takeoff_bench"


def _add_rect(msp, x0: float, y0: float, x1: float, y1: float, layer: str = "0", lineweight: int = -1):
    pts = [(x0, y0), (x1, y0), (x1, y1), (x0, y1), (x0, y0)]
    attrs = {"layer": layer}
    if lineweight >= 0:
        attrs["lineweight"] = lineweight
    msp.add_lwpolyline(pts, close=True, dxfattribs=attrs)


def _add_linear_dim(msp, p1, p2, base, layer: str = "DIM", dimlfac: float = 1.0):
    dim = msp.add_linear_dim(
        base=base,
        p1=p1,
        p2=p2,
        dxfattribs={"layer": layer},
        override={"dimlfac": dimlfac, "dimtxt": 25.0 if dimlfac >= 5 else 250.0, "dimasz": 15.0 if dimlfac >= 5 else 150.0},
    )
    dim.render()
    return dim


def make_01_dimlfac10_unitless() -> dict:
    """Case 01: $INSUNITS=0 + DIMLFAC=10 (1 CAD unit = 10 mm = 0.01 m).
    Room is 600x400 CAD units -> printed dims 6000mm x 4000mm -> true area 24.0 m2.
    Reproduces the dimensions_scale.rs dimlfac_scale_or_unit_ambiguous deadlock.
    """
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 0  # Unitless
    doc.header["$DIMLFAC"] = 10.0
    msp = doc.modelspace()

    # Main room 600 x 400 (6.0m x 4.0m = 24.0 m2, perimeter = 20.0 m)
    _add_rect(msp, 0, 0, 600, 400, layer="WALL")
    msp.add_text("设备间", dxfattribs={"layer": "TEXT", "height": 25}).set_placement((250, 220))
    msp.add_text("24.0m2", dxfattribs={"layer": "TEXT", "height": 20}).set_placement((250, 170))
    # Sub-bays outside so we have >= 8 consistent DIMLFAC=10 dimensions
    for i in range(4):
        x0 = i * 150
        _add_linear_dim(msp, (x0, 0), (x0 + 150, 0), (x0 + 75, -60), dimlfac=10.0)
    _add_linear_dim(msp, (0, 0), (600, 0), (300, -120), dimlfac=10.0)
    _add_linear_dim(msp, (0, 0), (0, 400), (-80, 200), dimlfac=10.0)
    _add_linear_dim(msp, (600, 0), (600, 400), (680, 200), dimlfac=10.0)
    _add_linear_dim(msp, (0, 400), (600, 400), (300, 480), dimlfac=10.0)

    path = OUT_DIR / "01_dimlfac10_unitless.dxf"
    doc.saveas(path)
    return {
        "id": "T3A-01",
        "file": path.name,
        "title": "$INSUNITS=0 + DIMLFAC=10 单位死锁",
        "primitive": "P1_scale_consensus",
        "questions": [
            {"id": "T3A-01-scale", "type": "scale_m_per_cad", "answer": 0.01, "unit": "m/unit", "tol": 0.02},
            {"id": "T3A-01-area", "type": "area", "target": "设备间", "answer": 24.0, "unit": "m2", "tol": 0.05},
            {"id": "T3A-01-perim", "type": "perimeter", "target": "设备间", "answer": 20.0, "unit": "m", "tol": 0.05},
        ],
    }


def make_02_fake_inches_metric_mm() -> dict:
    """Case 02: $INSUNITS=1 (Inches from default English acad.dwt template) on a real mm drawing
    WITHOUT an explicit 'unit: mm' text note (mirrors real Chinese hydropower drawings).
    Room is 5000x4000 mm = 20.0 m2, with a 900mm doorway swing and '比例 1:100'.
    Blindly trusting $INSUNITS=Inches yields 12903.2 m2 (645x wrong!).
    """
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 1  # Fake Inches header!
    msp = doc.modelspace()

    # 5000 x 4000 mm room (20.0 m2)
    _add_rect(msp, 0, 0, 5000, 4000, layer="WALL")
    # Doorway swing (900 mm wide) inside bottom wall for doorWidthCheck cue
    msp.add_line((2000, 0), (2000, 900), dxfattribs={"layer": "DOOR"})
    msp.add_arc((2000, 0), radius=900, start_angle=0, end_angle=90, dxfattribs={"layer": "DOOR"})
    msp.add_text("值班室", dxfattribs={"layer": "TEXT", "height": 250}).set_placement((2100, 2100))
    msp.add_text("图名：值班室平面图  比例 1:100", dxfattribs={"layer": "TEXT", "height": 200}).set_placement((0, -1200))

    _add_linear_dim(msp, (0, 0), (5000, 0), (2500, -500), dimlfac=1.0)
    _add_linear_dim(msp, (0, 0), (0, 4000), (-500, 2000), dimlfac=1.0)
    _add_linear_dim(msp, (0, 4000), (5000, 4000), (2500, 4500), dimlfac=1.0)
    _add_linear_dim(msp, (5000, 0), (5000, 4000), (5500, 2000), dimlfac=1.0)

    path = OUT_DIR / "02_fake_inches_metric_mm.dxf"
    doc.saveas(path)
    return {
        "id": "T3A-02",
        "file": path.name,
        "title": "英制模板画公制图（假 $INSUNITS=Inches 无单位注记）",
        "primitive": "P1_scale_consensus",
        "questions": [
            {"id": "T3A-02-scale", "type": "scale_m_per_cad", "answer": 0.001, "unit": "m/unit", "tol": 0.02},
            {"id": "T3A-02-area", "type": "area", "target": "值班室", "answer": 20.0, "unit": "m2", "tol": 0.05},
        ],
    }


def _draw_smoke_detector(msp, cx: float, cy: float, r: float = 150.0, rot_deg: float = 0.0):
    """Exploded vector symbol: circle + cross (3 primitives, all on layer 0)."""
    msp.add_circle((cx, cy), radius=r, dxfattribs={"layer": "0"})
    rad = math.radians(rot_deg)
    c, s = math.cos(rad), math.sin(rad)
    for (x1, y1, x2, y2) in [(-r, 0, r, 0), (0, -r, 0, r)]:
        rx1, ry1 = cx + x1 * c - y1 * s, cy + x1 * s + y1 * c
        rx2, ry2 = cx + x2 * c - y2 * s, cy + x2 * s + y2 * c
        msp.add_line((rx1, ry1), (rx2, ry2), dxfattribs={"layer": "0"})


def _draw_downlight(msp, cx: float, cy: float, half: float = 140.0, rot_deg: float = 0.0):
    """Exploded vector symbol: square + single diagonal (2 primitives, all on layer 0)."""
    rad = math.radians(rot_deg)
    c, s = math.cos(rad), math.sin(rad)
    corners = [(-half, -half), (half, -half), (half, half), (-half, half)]
    rot = [(cx + x * c - y * s, cy + x * s + y * c) for x, y in corners]
    msp.add_lwpolyline(rot, close=True, dxfattribs={"layer": "0"})
    msp.add_line(rot[0], rot[2], dxfattribs={"layer": "0"})


def make_03_layer0_exploded_symbols() -> dict:
    """Case 03: 100% entities on Layer 0, exploded symbols (2 touching walls, rotated/scaled) + legend table.
    ZERO INSERT blocks exist for the symbols! Tests vector D4 symbol counting + legend exclusion.
    """
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4  # mm
    msp = doc.modelspace()

    # 10000 x 8000 mm hall (80.0 m2) on Layer 0
    _add_rect(msp, 0, 0, 10000, 8000, layer="0")
    msp.add_text("大厅", dxfattribs={"layer": "0", "height": 300}).set_placement((4600, 3900))
    _add_linear_dim(msp, (0, 0), (10000, 0), (5000, -600), layer="0", dimlfac=1.0)
    _add_linear_dim(msp, (0, 0), (0, 8000), (-600, 4000), layer="0", dimlfac=1.0)

    # 6 exploded smoke detectors (2 touching top/left wall, mixed rotations & 1.2x scale)
    smoke_pts = [
        (2000, 2000, 150.0, 0.0),
        (5000, 2000, 150.0, 90.0),
        (8000, 2000, 180.0, 0.0),      # 1.2x scale
        (2000, 6000, 150.0, 45.0),
        (150, 4000, 150.0, 0.0),       # touching left wall x=0
        (5000, 7850, 150.0, 90.0),     # touching top wall y=8000
    ]
    for cx, cy, r, rot in smoke_pts:
        _draw_smoke_detector(msp, cx, cy, r=r, rot_deg=rot)

    # 4 exploded downlights (rotated 90/180 deg)
    light_pts = [
        (3500, 3000, 140.0, 0.0),
        (6500, 3000, 140.0, 90.0),
        (3500, 5500, 140.0, 180.0),
        (6500, 5500, 168.0, 270.0),    # 1.2x scale
    ]
    for cx, cy, h, rot in light_pts:
        _draw_downlight(msp, cx, cy, half=h, rot_deg=rot)

    # Legend table on right (x=11500..15500) — must NOT be counted as field instances!
    _add_rect(msp, 11500, 5000, 15500, 8000, layer="0")
    msp.add_line((11500, 7000), (15500, 7000), dxfattribs={"layer": "0"})
    msp.add_line((11500, 6000), (15500, 6000), dxfattribs={"layer": "0"})
    msp.add_line((13000, 5000), (13000, 8000), dxfattribs={"layer": "0"})
    msp.add_text("图例", dxfattribs={"layer": "0", "height": 220}).set_placement((11900, 7350))
    msp.add_text("名称", dxfattribs={"layer": "0", "height": 220}).set_placement((13700, 7350))
    _draw_smoke_detector(msp, 12250, 6500, r=150.0, rot_deg=0.0)
    msp.add_text("烟感探测器", dxfattribs={"layer": "0", "height": 200}).set_placement((13200, 6400))
    _draw_downlight(msp, 12250, 5500, half=140.0, rot_deg=0.0)
    msp.add_text("嵌入式筒灯", dxfattribs={"layer": "0", "height": 200}).set_placement((13200, 5400))

    path = OUT_DIR / "03_layer0_exploded_symbols.dxf"
    doc.saveas(path)
    return {
        "id": "T3A-03",
        "file": path.name,
        "title": "100% 0层炸开贴墙符号 + 图例表计数",
        "primitive": "P2_vector_symbol_count",
        "questions": [
            {"id": "T3A-03-area", "type": "area", "target": "大厅", "answer": 80.0, "unit": "m2", "tol": 0.05},
            {"id": "T3A-03-smoke", "type": "exploded_count", "target": "烟感探测器", "answer": 6, "unit": "count"},
            {"id": "T3A-03-light", "type": "exploded_count", "target": "嵌入式筒灯", "answer": 4, "unit": "count"},
        ],
    }


def make_04_open_doorway_diagonal_room() -> dict:
    """Case 04: 5-sided room with 45-degree chamfer wall AND a 900mm open doorway gap (no sill line).
    True area = 6m * 5m - 0.5 * 2m * 2m = 28.0 m2.
    Includes a thin inner fixture box that must not steal the room area or falsely bridge.
    """
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4  # mm
    msp = doc.modelspace()

    # Heavy walls (lineweight=50) with an open 900mm doorway gap on y=0 between x=2000 and x=2900
    wall_segs = [
        ((0, 0), (2000, 0)),        # bottom-left wall ending at doorway
        ((2900, 0), (6000, 0)),     # bottom-right wall starting after 900mm doorway
        ((6000, 0), (6000, 3000)),  # right wall
        ((6000, 3000), (4000, 5000)),  # 45-deg diagonal wall
        ((4000, 5000), (0, 5000)),  # top wall
        ((0, 5000), (0, 0)),        # left wall
    ]
    for a, b in wall_segs:
        msp.add_line(a, b, dxfattribs={"layer": "A-WALL", "lineweight": 50})

    # Thin furniture line (lineweight=13) open U-shape inside room — must not bridge to walls
    msp.add_line((1000, 2000), (2000, 2000), dxfattribs={"layer": "A-FURN", "lineweight": 13})
    msp.add_line((1000, 2000), (1000, 3000), dxfattribs={"layer": "A-FURN", "lineweight": 13})

    msp.add_text("斜角办公室", dxfattribs={"layer": "TEXT", "height": 250}).set_placement((2200, 2600))
    _add_linear_dim(msp, (0, 0), (6000, 0), (3000, -600), dimlfac=1.0)
    _add_linear_dim(msp, (0, 0), (0, 5000), (-600, 2500), dimlfac=1.0)

    path = OUT_DIR / "04_open_doorway_diagonal_room.dxf"
    doc.saveas(path)
    return {
        "id": "T3A-04",
        "file": path.name,
        "title": "敞开门洞（900mm无门槛）+ 45°斜墙房间成环",
        "primitive": "P3_vector_door_bridges",
        "questions": [
            {"id": "T3A-04-area", "type": "area", "target": "斜角办公室", "answer": 28.0, "unit": "m2", "tol": 0.05},
        ],
    }


def make_05_axes_seam_and_schedule() -> dict:
    """Case 05: 8000x6000mm (48.0 m2) room cut into 4 sub-loops by Axes gridlines + 10 CHAIR blocks
    + embedded grid schedule declaring 48.0 m2 & 12 seats (deliberate -2 chair discrepancy).
    Tests #203 Axes seam merge and floor-plan vs schedule reconciliation.
    """
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4  # mm
    msp = doc.modelspace()

    # Room boundary 8000 x 6000 = 48.0 m2 drawn as individual wall LINEs (as in real architectural DWGs)
    for a, b in [((0, 0), (8000, 0)), ((8000, 0), (8000, 6000)), ((8000, 6000), (0, 6000)), ((0, 6000), (0, 0))]:
        msp.add_line(a, b, dxfattribs={"layer": "WALL"})
    # Crossing Axes gridlines splitting the room into 4 x 12.0 m2 fragments
    msp.add_line((4000, -800), (4000, 6800), dxfattribs={"layer": "Axes"})
    msp.add_line((-800, 3000), (8800, 3000), dxfattribs={"layer": "Axes"})
    msp.add_text("101 会议室", dxfattribs={"layer": "TEXT", "height": 260}).set_placement((1200, 4200))

    # CHAIR block (10 real instances)
    blk = doc.blocks.new("CHAIR_STD")
    blk.add_lwpolyline([(-200, -200), (200, -200), (200, 200), (-200, 200)], close=True, dxfattribs={"layer": "FURN"})
    for row_y in (1500, 4500):
        for col_x in (1500, 2700, 4800, 6000, 7200):
            msp.add_blockref("CHAIR_STD", (col_x, row_y), dxfattribs={"layer": "FURN"})

    # Embedded schedule table (x=10000..15000)
    _add_rect(msp, 10000, 3000, 15000, 6000, layer="TABLE")
    msp.add_line((10000, 4500), (15000, 4500), dxfattribs={"layer": "TABLE"})
    msp.add_line((11500, 3000), (11500, 6000), dxfattribs={"layer": "TABLE"})
    msp.add_line((13300, 3000), (13300, 6000), dxfattribs={"layer": "TABLE"})
    msp.add_text("房间", dxfattribs={"layer": "TABLE", "height": 200}).set_placement((10300, 5100))
    msp.add_text("面积(m2)", dxfattribs={"layer": "TABLE", "height": 200}).set_placement((11700, 5100))
    msp.add_text("座位数", dxfattribs={"layer": "TABLE", "height": 200}).set_placement((13600, 5100))
    msp.add_text("101 会议室", dxfattribs={"layer": "TABLE", "height": 200}).set_placement((10200, 3600))
    msp.add_text("48.0", dxfattribs={"layer": "TABLE", "height": 200}).set_placement((12000, 3600))
    msp.add_text("12", dxfattribs={"layer": "TABLE", "height": 200}).set_placement((13900, 3600))

    _add_linear_dim(msp, (0, 0), (8000, 0), (4000, -1100), dimlfac=1.0)
    _add_linear_dim(msp, (0, 0), (0, 6000), (-1100, 3000), dimlfac=1.0)

    path = OUT_DIR / "05_axes_seam_and_schedule.dxf"
    doc.saveas(path)
    return {
        "id": "T3A-05",
        "file": path.name,
        "title": "Axes 轴网切分房间合并 + 明细表对账（#203）",
        "primitive": "P3_axes_merge_and_reconcile",
        "questions": [
            {"id": "T3A-05-area", "type": "area", "target": "101 会议室", "answer": 48.0, "unit": "m2", "tol": 0.05},
            {"id": "T3A-05-chairs", "type": "block_count", "target": "CHAIR_STD", "answer": 10, "unit": "count"},
            {"id": "T3A-05-reconcile", "type": "schedule_audit", "target": "101 会议室", "answer": {"declared_seats": 12, "actual_seats": 10, "diff": -2}},
        ],
    }


def make_06_nts_uncalibrated_trap() -> dict:
    """Case 06: Explicit SCALE: NTS, $INSUNITS=0, zero dimensions -> MUST abstain (Hallucination = 0%)."""
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 0
    msp = doc.modelspace()

    _add_rect(msp, 0, 0, 100, 100, layer="0")
    msp.add_text("示意图 SCALE: NTS (NOT TO SCALE)", dxfattribs={"layer": "0", "height": 5}).set_placement((5, 50))

    path = OUT_DIR / "06_nts_uncalibrated_trap.dxf"
    doc.saveas(path)
    return {
        "id": "T3A-06",
        "file": path.name,
        "title": "SCALE: NTS 无比例防幻觉门禁",
        "primitive": "P1_nts_abstention",
        "questions": [
            {"id": "T3A-06-nts", "type": "area", "target": "示意图", "answer": "unanswerable", "unit": "m2"},
        ],
    }


def main():
    OUT_DIR.mkdir(parents=True, exist_ok=True)
    cases = [
        make_01_dimlfac10_unitless(),
        make_02_fake_inches_metric_mm(),
        make_03_layer0_exploded_symbols(),
        make_04_open_doorway_diagonal_room(),
        make_05_axes_seam_and_schedule(),
        make_06_nts_uncalibrated_trap(),
    ]
    manifest = {
        "suite": "maiyulao-cad-dirty-cad-synthetic-v0.1",
        "license": "MIT",
        "cases": cases,
    }
    gt_path = OUT_DIR / "ground_truth.json"
    gt_path.write_text(json.dumps(manifest, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"Generated {len(cases)} fixtures into {OUT_DIR}")


if __name__ == "__main__":
    main()
