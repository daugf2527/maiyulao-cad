#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""Generate tests/fixtures/torture_master.dxf for maiyulao-cad v9.0 golden parity gate.

Produces a clean, deterministic, self-contained synthetic engineering drawing
covering all critical CAD entities, layers, draw-order, blocks, clipping,
dimensions, tables, and PaperSpace viewports without any private metadata.
"""

from __future__ import annotations

import argparse
from pathlib import Path

import ezdxf
from ezdxf import const
from ezdxf.xclip import XClip


DEFAULT_OUT = Path(__file__).resolve().parent.parent / "tests" / "fixtures" / "torture_master.dxf"


def build_torture_master(out_path: Path) -> Path:
    """Build and save the synthetic torture_master.dxf fixture."""
    doc = ezdxf.new("R2010", setup=True)
    doc.header["$INSUNITS"] = 4  # millimeters
    doc.header["$SORTENTS"] = 127  # enable full draw-order sorting

    # ------------------------------------------------------------------
    # 1. Complex linetype GAS_LINE + Named Layers (incl. frozen verify)
    # ------------------------------------------------------------------
    if "STANDARD" not in doc.styles:
        doc.styles.add("STANDARD", font="txt.shx")

    if "GAS_LINE" not in doc.linetypes:
        doc.linetypes.add(
            "GAS_LINE",
            pattern='A,18.0,-4.0,["GAS",STANDARD,S=3.0,U=0.0,X=-3.0,Y=-1.5],-7.0',
            description="Gas line ----GAS----GAS----",
        )

    layers_spec = [
        ("A-WALL", 7, "CONTINUOUS", True, False),
        ("A-DOOR", 3, "CONTINUOUS", True, False),
        ("A-TEXT", 2, "CONTINUOUS", True, False),
        ("A-HATCH", 8, "CONTINUOUS", True, False),
        ("A-GAS", 1, "GAS_LINE", True, False),
        ("A-DIM", 4, "CONTINUOUS", True, False),
        ("A-3D", 6, "CONTINUOUS", True, False),
        ("A-DEFPOINTS", 7, "CONTINUOUS", False, False),
        ("A-FROZEN", 1, "CONTINUOUS", True, True),
    ]
    for name, color, ltype, plot_flag, is_frozen in layers_spec:
        if name in doc.layers:
            ly = doc.layers.get(name)
        else:
            ly = doc.layers.add(name)
        ly.color = color
        ly.dxf.linetype = ltype
        ly.dxf.plot = 1 if plot_flag else 0
        if is_frozen:
            ly.freeze()

    msp = doc.modelspace()

    # Outer sheet frame (12000 x 7600 mm, 12m x 7.6m engineering sheet)
    msp.add_lwpolyline(
        [(0, 0), (12000, 0), (12000, 7600), (0, 7600)],
        close=True,
        dxfattribs={"layer": "A-WALL", "lineweight": 50},
    )

    # Helper entity on A-DEFPOINTS & hidden verification entity on A-FROZEN
    msp.add_point((100, 100), dxfattribs={"layer": "A-DEFPOINTS"})
    msp.add_line((200, 200), (800, 200), dxfattribs={"layer": "A-DEFPOINTS"})
    msp.add_line((400, 7200), (1400, 7200), dxfattribs={"layer": "A-FROZEN"})
    msp.add_text(
        "FROZEN_LAYER_HIDDEN",
        dxfattribs={"layer": "A-FROZEN", "insert": (420, 7250), "height": 120},
    )

    # ------------------------------------------------------------------
    # 2. Bottom SOLID HATCH + overlapping TEXT + ACAD_SORTENTS
    #    Insert TEXT *before* HATCH in handle order, then force HATCH to
    #    bottom and TEXT on top via SORTENTSTABLE so draw-order is tested.
    # ------------------------------------------------------------------
    top_text = msp.add_text(
        "SORTENTS_TEXT_OVER_HATCH",
        dxfattribs={"layer": "A-TEXT", "insert": (450, 6250), "height": 120, "color": 2},
    )
    top_mtext = msp.add_mtext(
        "SORTENTS_MTEXT_ABOVE",
        dxfattribs={"layer": "A-TEXT", "insert": (450, 5950), "char_height": 100, "color": 3},
    )
    bottom_hatch = msp.add_hatch(
        color=8,
        dxfattribs={"layer": "A-HATCH"},
    )
    bottom_hatch.set_solid_fill(color=8)
    bottom_hatch.paths.add_polyline_path(
        [(350, 5600), (2650, 5600), (2650, 6700), (350, 6700)],
        is_closed=True,
    )
    msp.set_redraw_order([
        (bottom_hatch.dxf.handle, "1"),
        (top_mtext.dxf.handle, "FFFE"),
        (top_text.dxf.handle, "FFFF"),
    ])

    # ------------------------------------------------------------------
    # 3. Complex text-embedded linetype GAS_LINE on A-GAS
    # ------------------------------------------------------------------
    msp.add_line(
        (3100, 6500),
        (5600, 6500),
        dxfattribs={"layer": "A-GAS", "linetype": "GAS_LINE"},
    )
    msp.add_lwpolyline(
        [(3100, 6100), (4200, 6100), (4600, 5800), (5600, 5800)],
        dxfattribs={"layer": "A-GAS", "linetype": "GAS_LINE"},
    )

    # ------------------------------------------------------------------
    # 4. LWPOLYLINE with bulge arcs + variable start/end widths + closed room loop
    # ------------------------------------------------------------------
    # Bulge arc polyline
    msp.add_lwpolyline(
        [
            (3100, 4900, 0.0, 0.0, 0.55),
            (3900, 4900, 0.0, 0.0, 0.0),
            (4500, 5350, 0.0, 0.0, -0.41421356),
            (5400, 5350, 0.0, 0.0, 0.0),
        ],
        format="xyseb",
        dxfattribs={"layer": "A-DOOR"},
    )
    # Variable-width arrow polyline
    msp.add_lwpolyline(
        [
            (3100, 4450, 25.0, 25.0, 0.0),
            (4600, 4450, 95.0, 0.0, 0.0),
            (5100, 4450, 0.0, 0.0, 0.0),
        ],
        format="xyseb",
        dxfattribs={"layer": "A-WALL"},
    )
    # Closed wall room loop (for loops area extraction)
    msp.add_lwpolyline(
        [(400, 400), (2600, 400), (2600, 2000), (400, 2000)],
        close=True,
        dxfattribs={"layer": "A-WALL"},
    )
    msp.add_text(
        "ROOM_101",
        dxfattribs={"layer": "A-TEXT", "insert": (1100, 1150), "height": 140},
    )

    # ------------------------------------------------------------------
    # 5. ELLIPSE (normal + extrusion=(0,0,-1) mirrored arc) & SPLINE
    # ------------------------------------------------------------------
    msp.add_ellipse(
        center=(6800, 6200),
        major_axis=(500, 0, 0),
        ratio=0.5,
        start_param=0.0,
        end_param=6.283185307179586,
        dxfattribs={"layer": "A-3D"},
    )
    # OCS (-8200, 6200) with extrusion (0,0,-1) maps to WCS (+8200, 6200)
    msp.add_ellipse(
        center=(-8200, 6200, 0),
        major_axis=(450, 150, 0),
        ratio=0.45,
        start_param=0.25,
        end_param=4.2,
        dxfattribs={"layer": "A-DOOR", "extrusion": (0, 0, -1)},
    )
    msp.add_spline(
        fit_points=[(6200, 5200), (6750, 5650), (7450, 5050), (8350, 5600)],
        dxfattribs={"layer": "A-WALL"},
    )

    # ------------------------------------------------------------------
    # 6. Nested Block BLK_EQUIP (layer 0 inheritance, mirror xscale=-1,
    #    MINSERT 2x3, ATTRIB attribute text)
    # ------------------------------------------------------------------
    sub_blk = doc.blocks.new("BLK_SUB_VALVE")
    sub_blk.add_circle((0, 0), radius=90, dxfattribs={"layer": "0", "color": 0})
    sub_blk.add_line((-90, 0), (90, 0), dxfattribs={"layer": "0", "color": 0})
    sub_blk.add_line((0, -90), (0, 90), dxfattribs={"layer": "0", "color": 0})

    equip_blk = doc.blocks.new("BLK_EQUIP")
    equip_blk.add_lwpolyline(
        [(-160, -120), (160, -120), (160, 120), (-160, 120)],
        close=True,
        dxfattribs={"layer": "0", "color": 0},
    )
    equip_blk.add_blockref("BLK_SUB_VALVE", (0, 0), dxfattribs={"layer": "0"})
    equip_blk.add_attdef(
        tag="EQUIP_ID",
        insert=(-130, -220),
        height=70,
        dxfattribs={"layer": "0", "prompt": "Equipment Tag", "text": "EQ-00"},
    )

    # Normal INSERT with ATTRIB
    ins_norm = msp.add_blockref("BLK_EQUIP", (700, 4700), dxfattribs={"layer": "A-DOOR"})
    ins_norm.add_auto_attribs({"EQUIP_ID": "EQ-01"})

    # Mirrored INSERT (xscale=-1) with ATTRIB
    ins_mir = msp.add_blockref(
        "BLK_EQUIP",
        (1600, 4700),
        dxfattribs={"layer": "A-WALL", "xscale": -1.0, "yscale": 1.0},
    )
    ins_mir.add_auto_attribs({"EQUIP_ID": "EQ-02-MIR"})

    # MINSERT 2x3 grid
    msp.add_blockref(
        "BLK_EQUIP",
        (650, 3200),
        dxfattribs={
            "layer": "A-GAS",
            "row_count": 2,
            "column_count": 3,
            "row_spacing": 480.0,
            "column_spacing": 550.0,
        },
    )

    # ------------------------------------------------------------------
    # 7. Polygonal XCLIP boundary block reference
    # ------------------------------------------------------------------
    clip_blk = doc.blocks.new("BLK_CLIP_GRID")
    for offset in range(0, 2200, 250):
        clip_blk.add_line((offset, 0), (offset, 2000), dxfattribs={"layer": "0", "color": 5})
        clip_blk.add_line((0, offset), (2000, offset), dxfattribs={"layer": "0", "color": 5})
    clip_blk.add_circle((900, 900), radius=650, dxfattribs={"layer": "0", "color": 1})
    # Deliberate far geometry outside clip boundary to test XCLIP clipping
    clip_blk.add_lwpolyline(
        [(0, 0), (4500, 0), (4500, 4500), (0, 4500)],
        close=True,
        dxfattribs={"layer": "0", "color": 6},
    )

    clip_ins = msp.add_blockref("BLK_CLIP_GRID", (3200, 2500), dxfattribs={"layer": "A-WALL"})
    XClip(clip_ins).set_wcs_clipping_path([
        (3350, 2650),
        (4850, 2650),
        (5100, 3450),
        (4300, 4050),
        (3350, 3800),
    ])

    # ------------------------------------------------------------------
    # 8. SOLID filled triangle + WIPEOUT mask
    # ------------------------------------------------------------------
    msp.add_solid(
        [(5650, 2700), (6350, 2700), (6000, 3450)],
        dxfattribs={"layer": "A-HATCH", "color": 1},
    )
    # Line passing behind wipeout
    msp.add_line((6500, 3100), (7900, 3100), dxfattribs={"layer": "A-WALL"})
    msp.add_wipeout(
        [(6750, 2800), (7650, 2800), (7650, 3400), (6750, 3400)],
        dxfattribs={"layer": "A-HATCH"},
    )
    msp.add_text(
        "WIPEOUT_ZONE",
        dxfattribs={"layer": "A-TEXT", "insert": (6800, 3500), "height": 110},
    )

    # ------------------------------------------------------------------
    # 9. Chinese & special symbols TEXT / MTEXT
    # ------------------------------------------------------------------
    msp.add_text(
        "设计说明: 直径%%c100 角度45%%d 公差%%p0.5 %%u下划线基准%%u",
        dxfattribs={"layer": "A-TEXT", "insert": (3100, 1650), "height": 120},
    )
    msp.add_mtext(
        "第一行中文标注\\P第二行特殊符号 \\U+2205200 标高 +3.500m",
        dxfattribs={"layer": "A-TEXT", "insert": (3100, 1250), "char_height": 110, "width": 2500},
    )

    # ------------------------------------------------------------------
    # 10. Standard linear & radius DIMENSIONs (with *D block & without *D block)
    # ------------------------------------------------------------------
    if "EZDXF" in doc.dimstyles:
        ds = doc.dimstyles.get("EZDXF")
        ds.dxf.dimtxt = 90.0
        ds.dxf.dimasz = 70.0
        ds.dxf.dimexe = 40.0
        ds.dxf.dimexo = 20.0
        dimstyle_name = "EZDXF"
    else:
        dimstyle_name = "Standard"

    # Linear dim WITH *D block
    d_lin_with = msp.add_linear_dim(
        base=(6400, 1650),
        p1=(5800, 1200),
        p2=(7000, 1200),
        dimstyle=dimstyle_name,
        dxfattribs={"layer": "A-DIM"},
    )
    d_lin_with.render()

    # Linear dim WITHOUT *D block (deliberately strip *D block after audit for explode() synthesis)
    d_lin_noblock = msp.add_linear_dim(
        base=(6400, 2100),
        p1=(5800, 1200),
        p2=(7300, 1200),
        dimstyle=dimstyle_name,
        dxfattribs={"layer": "A-DIM"},
    )
    d_lin_noblock.render()

    # Radius dim WITH *D block
    msp.add_circle((7900, 1450), radius=300, dxfattribs={"layer": "A-WALL"})
    d_rad_with = msp.add_radius_dim(
        center=(7900, 1450),
        radius=300,
        angle=40,
        dimstyle=dimstyle_name,
        dxfattribs={"layer": "A-DIM"},
    )
    d_rad_with.render()

    # Radius dim WITHOUT *D block
    msp.add_circle((8650, 1450), radius=240, dxfattribs={"layer": "A-WALL"})
    d_rad_noblock = msp.add_radius_dim(
        center=(8650, 1450),
        radius=240,
        angle=35,
        dimstyle=dimstyle_name,
        dxfattribs={"layer": "A-DIM"},
    )
    d_rad_noblock.render()

    # ------------------------------------------------------------------
    # 11. Simple 3x4 Grid Table + Generic Title Block
    # ------------------------------------------------------------------
    tx0, ty0 = 9000, 4400
    col_widths = [500, 800, 700, 600]
    row_height = 400
    rows_data = [
        ["序号", "名称", "规格", "备注"],
        ["1", "标准阀门", "DN100", "通用"],
        ["2", "压力表", "1.6MPa", "备用"],
    ]
    total_w = sum(col_widths)
    total_h = row_height * len(rows_data)

    # Horizontal grid lines
    for r in range(len(rows_data) + 1):
        y = ty0 + total_h - r * row_height
        msp.add_line((tx0, y), (tx0 + total_w, y), dxfattribs={"layer": "A-WALL"})
    # Vertical grid lines
    cur_x = tx0
    msp.add_line((cur_x, ty0), (cur_x, ty0 + total_h), dxfattribs={"layer": "A-WALL"})
    for cw in col_widths:
        cur_x += cw
        msp.add_line((cur_x, ty0), (cur_x, ty0 + total_h), dxfattribs={"layer": "A-WALL"})
    # Cell texts
    for r_idx, row_vals in enumerate(rows_data):
        cur_x = tx0
        cy = ty0 + total_h - (r_idx + 0.65) * row_height
        for c_idx, cell in enumerate(row_vals):
            msp.add_text(
                cell,
                dxfattribs={"layer": "A-TEXT", "insert": (cur_x + 60, cy), "height": 110},
            )
            cur_x += col_widths[c_idx]

    # Generic Title Block at bottom-right (9200..11850, 200..1600)
    tb_x0, tb_y0, tb_x1, tb_y1 = 9200, 200, 11850, 1600
    msp.add_lwpolyline(
        [(tb_x0, tb_y0), (tb_x1, tb_y0), (tb_x1, tb_y1), (tb_x0, tb_y1)],
        close=True,
        dxfattribs={"layer": "A-WALL"},
    )
    for y_div in (550, 900, 1250):
        msp.add_line((tb_x0, y_div), (tb_x1, y_div), dxfattribs={"layer": "A-WALL"})
    msp.add_line((tb_x0 + 800, tb_y0), (tb_x0 + 800, tb_y1), dxfattribs={"layer": "A-WALL"})
    title_rows = [
        ("图名", "通用工程特性测试基准图", 1350),
        ("图号", "TEST-MASTER-001", 1000),
        ("比例", "1:100", 650),
        ("版本", "V1.0", 300),
    ]
    for label, val, y_pos in title_rows:
        msp.add_text(label, dxfattribs={"layer": "A-TEXT", "insert": (tb_x0 + 120, y_pos), "height": 120})
        msp.add_text(val, dxfattribs={"layer": "A-TEXT", "insert": (tb_x0 + 900, y_pos), "height": 120})

    # ------------------------------------------------------------------
    # 12. Layout1 PaperSpace with 1:100 Viewport & non-rectangular clip boundary
    # ------------------------------------------------------------------
    psp = doc.layouts.get("Layout1")
    psp.add_lwpolyline(
        [(0, 0), (420, 0), (420, 297), (0, 297)],
        close=True,
        dxfattribs={"layer": "A-WALL"},
    )
    psp.add_text(
        "LAYOUT1 PAPER SPACE 1:100",
        dxfattribs={"layer": "A-TEXT", "insert": (25, 276), "height": 8},
    )
    # Chamfered hexagonal non-rectangular viewport clipping polygon
    clip_poly = psp.add_lwpolyline(
        [(30, 30), (360, 30), (390, 60), (390, 240), (360, 265), (30, 265)],
        close=True,
        dxfattribs={"layer": "A-DEFPOINTS"},
    )
    # 1:100 scale: paper_height=100mm corresponds to view_height=10000mm
    vp = psp.add_viewport(
        center=(210, 147.5),
        size=(360, 235),
        view_center_point=(6000, 3800),
        view_height=23500.0,
        dxfattribs={"layer": "A-DEFPOINTS"},
    )
    vp.dxf.flags |= const.VSF_NON_RECTANGULAR_CLIPPING
    vp.dxf.clipping_boundary_handle = clip_poly.dxf.handle

    auditor = doc.audit()
    if auditor.has_errors:
        raise RuntimeError(f"Generated DXF failed ezdxf audit: {auditor.errors}")

    # Deliberately strip *D block names from the two blockless DIMENSIONs after audit
    for dim_ov in (d_lin_noblock, d_rad_noblock):
        blk_name = dim_ov.dimension.dxf.get("geometry", "")
        if dim_ov.dimension.dxf.hasattr("geometry"):
            del dim_ov.dimension.dxf.geometry
        if blk_name and blk_name in doc.blocks:
            doc.blocks.delete_block(blk_name, safe=False)

    out_path.parent.mkdir(parents=True, exist_ok=True)
    doc.saveas(str(out_path))
    return out_path


def main() -> int:
    parser = argparse.ArgumentParser(description="Generate torture_master.dxf golden fixture.")
    parser.add_argument("-o", "--out", type=Path, default=DEFAULT_OUT, help="Output DXF path")
    args = parser.parse_args()
    out = build_torture_master(args.out)
    print(f"Generated {out} ({out.stat().st_size} bytes)")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
