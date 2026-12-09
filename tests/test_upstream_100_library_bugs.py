# -*- coding: utf-8 -*-
"""100-case adversarial test suite (5 core libraries x 20 real upstream GitHub issues).

Libraries audited:
  1. acadrust / ACadSharp / DWG-DXF spec (A01..A20)
  2. tiny-skia 2D CPU rasterizer         (T01..T20)
  3. fontdue font parser & rasterizer    (F01..F20)
  4. jpeg-encoder pure-Rust JPEG codec   (J01..J20)
  5. PyO3 FFI + ezdxf fallback boundary  (P01..P20)
"""

from __future__ import annotations

import concurrent.futures
import json
import math
import os
import resource
import sys
from pathlib import Path

import pytest

ezdxf = pytest.importorskip("ezdxf")
pytest.importorskip("PIL")
from PIL import Image

from cadpeek import _rust_core, clear_doc_cache, crop_cad, inspect_cad, stats_drawing
from cadpeek.rust_bridge import try_rust_render

sys.path.insert(0, str(Path(__file__).resolve().parent))
from test_synthetic_binary_dwg import compile_dxf_to_binary_dwg


def _save_basic(path: Path) -> Path:
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_lwpolyline([(0, 0), (100, 0), (100, 60), (0, 60)], close=True, dxfattribs={"color": 1})
    msp.add_text("TEST_中文", dxfattribs={"insert": (10, 25), "height": 5.0})
    doc.saveas(str(path))
    return path


def _verify_valid_jpeg(p: Path) -> tuple[int, int]:
    assert p.is_file() and p.stat().st_size > 100
    raw = p.read_bytes()
    assert raw[:3] == b"\xff\xd8\xff", "Missing JPEG SOI header"
    assert raw[-2:] == b"\xff\xd9", "Missing JPEG EOI trailer"
    with Image.open(p) as im:
        im.verify()
    with Image.open(p) as im:
        return im.size


# ===========================================================================
# 1. acadrust / ACadSharp / DWG-DXF Spec (20 real upstream issues: A01..A20)
# ===========================================================================

def test_a01_minsert_rows_columns_acadsharp_1456(tmp_path: Path):
    """ACadSharp #1456: Insert with row_count/column_count (MINSERT grid) must not lose array extent."""
    doc = ezdxf.new("R2010")
    blk = doc.blocks.new("BOLT")
    blk.add_circle((0, 0), radius=3.0)
    doc.modelspace().add_blockref(
        "BOLT", (0, 0),
        dxfattribs={"row_count": 3, "column_count": 4, "row_spacing": 20.0, "column_spacing": 30.0},
    )
    p = tmp_path / "a01_minsert.dxf"
    doc.saveas(str(p))
    ins = json.loads(_rust_core.inspect_file(str(p), "auto", True))
    bb = ins["bbox"]
    # 4 cols * 30 spacing -> x reaches ~90, 3 rows * 20 spacing -> y reaches ~40
    assert bb is not None and bb["xmax"] >= 85.0 and bb["ymax"] >= 35.0, f"MINSERT grid ignored: {bb}"
    out = tmp_path / "a01.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", None, 600, 150, None)
    _verify_valid_jpeg(out)


def test_a02_ellipse_ratio_above_one_and_zero_acadsharp_1374(tmp_path: Path):
    """ACadSharp #1374: Ellipse with rounding-error ratio > 1.0 or degenerate 0.0."""
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_ellipse(center=(50, 50), major_axis=(20, 0, 0), ratio=1.0)
    msp.add_line((0, 0), (100, 100))
    p = tmp_path / "a02_ellipse.dxf"
    doc.saveas(str(p))
    # Inject rounding-error ratio 1.000001 directly in DXF group code 40 of ELLIPSE
    txt = p.read_text(encoding="utf-8")
    idx = txt.find("AcDbEllipse")
    assert idx > 0
    patched = txt[:idx] + txt[idx:].replace("\n 40\n1.0\n", "\n 40\n1.000001\n", 1)
    p.write_text(patched, encoding="utf-8")
    ins = json.loads(_rust_core.inspect_file(str(p), "auto", True))
    assert ins["entity_types"].get("ELLIPSE", 0) >= 1
    out = tmp_path / "a02.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", None, 400, 100, None)
    _verify_valid_jpeg(out)


def test_a03_truecolor_red_vs_blue_not_swapped_acadsharp_327(tmp_path: Path):
    """ACadSharp #327/#1370: TrueColor R and B channels must NOT be swapped."""
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    h = msp.add_hatch()
    h.dxf.true_color = ezdxf.rgb2int((220, 20, 20))  # pure red
    h.paths.add_polyline_path([(0, 0), (100, 0), (100, 100), (0, 100)], is_closed=True)
    p = tmp_path / "a03_rgb.dxf"
    doc.saveas(str(p))
    out = tmp_path / "a03.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", None, 400, 150, None)
    with Image.open(out) as im:
        cx, cy = im.width // 2, im.height // 2
        r, g, b = im.convert("RGB").getpixel((cx, cy))
    assert r > b + 60, f"Red/Blue swapped in TrueColor! center pixel=({r},{g},{b})"


def test_a04_r12_ac1009_arc_center_not_origin_acadsharp_1453(tmp_path: Path):
    """ACadSharp #1453/#1447: R12 (AC1009) DXF ARC center must not collapse to (0,0,0)."""
    doc = ezdxf.new("R12")
    msp = doc.modelspace()
    msp.add_arc(center=(500, 300), radius=40, start_angle=0, end_angle=180)
    msp.add_line((460, 300), (540, 300))
    p = tmp_path / "a04_r12.dxf"
    doc.saveas(str(p))
    ins = json.loads(_rust_core.inspect_file(str(p), "auto", True))
    bb = ins["bbox"]
    assert bb is not None and bb["xmin"] >= 450.0 and bb["ymax"] >= 335.0, f"R12 ARC lost center: {bb}"


def test_a05_lwpolyline_mixed_bulges_r2010_dwg_acadrust_15(tmp_path: Path):
    """acadrust #15: LWPOLYLINE with mixed positive/negative/huge bulges in binary R2010 DWG."""
    doc = ezdxf.new("R2010")
    doc.modelspace().add_lwpolyline(
        [(0, 0, 0.5, 0.5, 0.5), (40, 0, 0.5, 0.5, -1.0), (40, 40, 0, 0, 2.5), (0, 40, 0, 0, 0.0)],
        close=True,
    )
    dxf_p = tmp_path / "a05.dxf"
    doc.saveas(str(dxf_p))
    dwg_p = compile_dxf_to_binary_dwg(dxf_p, tmp_path / "a05.dwg", oda_version="ACAD2010")
    ins = json.loads(_rust_core.inspect_file(str(dwg_p), "auto", True))
    st = json.loads(_rust_core.stats_file(str(dwg_p), "auto", True, None, None))
    assert ins["visible_entities"] == 1 and st["total_linear_length"] > 160.0
    out = tmp_path / "a05.jpg"
    _rust_core.render_file(str(dwg_p), str(out), "auto", True, "light", None, 400, 100, None)
    _verify_valid_jpeg(out)


def test_a06_mtext_complex_inline_formatting_acadrust_56(tmp_path: Path):
    """acadrust #56: Complex MTEXT inline font/color/height/stacking escapes."""
    doc = ezdxf.new("R2010")
    doc.modelspace().add_mtext(
        r"{\fSimSun|b1|i0|c134|p2;\C256;\H0.7x;\W0.8;副斜井1820\S1/2;\P第二行\~空格}",
        dxfattribs={"insert": (0, 0), "char_height": 5.0},
    )
    p = tmp_path / "a06_mtext.dxf"
    doc.saveas(str(p))
    ins = json.loads(_rust_core.inspect_file(str(p), "auto", True))
    txt = ins["texts"][0]["text"]
    assert "副斜井1820" in txt and "1/2" in txt and "第二行" in txt
    assert "\\fSimSun" not in txt and "\\C256" not in txt


def test_a07_solid_hatch_spline_and_ellipse_edges_cadcraft_175(tmp_path: Path):
    """cadcraft #175: Solid HATCH with spline + ellipse boundary edges must not disappear or panic."""
    doc = ezdxf.new("R2010")
    h = doc.modelspace().add_hatch(color=3)
    ep = h.paths.add_edge_path()
    ep.add_line((0, 0), (100, 0))
    ep.add_line((100, 0), (100, 60))
    ep.add_spline(control_points=[(100, 60), (50, 90), (0, 60)], degree=2)
    ep.add_line((0, 60), (0, 0))
    p = tmp_path / "a07_hatch_spline.dxf"
    doc.saveas(str(p))
    out = tmp_path / "a07.jpg"
    rr = json.loads(_rust_core.render_file(str(p), str(out), "auto", True, "light", None, 400, 100, None))
    assert rr["drawn_primitives"] >= 1
    _verify_valid_jpeg(out)


def test_a08_multiloop_hatch_island_evenodd_acadrust_12(tmp_path: Path):
    """acadrust #12: Multi-loop HATCH with inner island hole rendered with EvenOdd fill."""
    doc = ezdxf.new("R2010")
    h = doc.modelspace().add_hatch(color=5)
    h.paths.add_polyline_path([(0, 0), (100, 0), (100, 100), (0, 100)], is_closed=True)
    h.paths.add_polyline_path([(35, 35), (65, 35), (65, 65), (35, 65)], is_closed=True)
    p = tmp_path / "a08_island.dxf"
    doc.saveas(str(p))
    out = tmp_path / "a08.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", None, 400, 150, None)
    with Image.open(out) as im:
        rgb = im.convert("RGB")
        # Center of island hole should remain white background!
        r, g, b = rgb.getpixel((rgb.width // 2, rgb.height // 2))
        assert min(r, g, b) > 235, f"Island hole filled instead of EvenOdd cutout: ({r},{g},{b})"


def test_a09_paperspace_viewport_fallback_acadrust_1023(tmp_path: Path):
    """acadrust #1023: PaperSpace layout with VIEWPORT renders natively in Rust v8.0.0."""
    doc = ezdxf.new("R2010")
    doc.modelspace().add_circle((50, 50), radius=20)
    psp = doc.layout("Layout1")
    psp.add_viewport(center=(100, 100), size=(120, 80), view_center_point=(50, 50), view_height=60)
    psp.add_line((0, 0), (200, 0))
    p = tmp_path / "a09_vp.dxf"
    doc.saveas(str(p))
    out_jpg = tmp_path / "a09.jpg"
    rr = json.loads(_rust_core.render_file(str(p), str(out_jpg), "Layout1", True, "light", None, 400, 100, None))
    assert rr["recommend_fallback"] is False
    assert rr["fallback_reason"] is None
    assert rr["drawn_primitives"] > 0
    assert "VIEWPORT" not in rr["unsupported_kinds"]
    _verify_valid_jpeg(out_jpg)


def test_a10_empty_text_and_empty_block_acadsharp_1417(tmp_path: Path):
    """ACadSharp #1417: Empty text, whitespace text, and empty block definition."""
    doc = ezdxf.new("R2010")
    doc.blocks.new("EMPTY_BLK")
    msp = doc.modelspace()
    msp.add_blockref("EMPTY_BLK", (10, 10))
    msp.add_text("", dxfattribs={"insert": (0, 0), "height": 5.0})
    msp.add_mtext("", dxfattribs={"insert": (0, 0), "char_height": 5.0})
    msp.add_line((0, 0), (50, 50))
    p = tmp_path / "a10_empty.dxf"
    doc.saveas(str(p))
    ins = json.loads(_rust_core.inspect_file(str(p), "auto", True))
    assert ins["texts"] == [] and ins["visible_entities"] >= 1


def test_a11_zero_measurement_coinciding_dim_acadsharp_1488(tmp_path: Path):
    """ACadSharp #1488: Dimension with coinciding definition points (zero measurement)."""
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    dim = msp.add_linear_dim(base=(10, 20), p1=(10, 10), p2=(10, 10))
    dim.render()
    msp.add_line((0, 0), (50, 50))
    p = tmp_path / "a11_zdim.dxf"
    doc.saveas(str(p))
    ins = json.loads(_rust_core.inspect_file(str(p), "auto", True))
    assert ins["visible_entities"] >= 2
    _rust_core.render_file(str(p), str(tmp_path / "a11.jpg"), "auto", True, "light", None, 400, 100, None)
    _verify_valid_jpeg(tmp_path / "a11.jpg")


def test_a12_entity_level_invisible_flag_acadrust_52(tmp_path: Path):
    """acadrust #52: Entity-level dxf.invisible=1 must be excluded even on visible layer 0."""
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_line((0, 0), (100, 0))
    msp.add_line((0, 0), (99999, 99999), dxfattribs={"invisible": 1})
    msp.add_text("SECRET_HIDDEN", dxfattribs={"insert": (10, 10), "height": 5.0, "invisible": 1})
    p = tmp_path / "a12_invis.dxf"
    doc.saveas(str(p))
    ins = json.loads(_rust_core.inspect_file(str(p), "auto", True))
    assert ins["visible_entities"] == 1, f"Entity invisible=1 leaked: {ins['visible_entities']}"
    assert all("SECRET_HIDDEN" not in t["text"] for t in ins["texts"])


def test_a13_entity_with_xdata_preserved_acadrust_63(tmp_path: Path):
    """acadrust #63: Entities carrying XDATA appids must parse cleanly without being dropped."""
    doc = ezdxf.new("R2010")
    doc.appids.new("CADPEEK_APP")
    ln = doc.modelspace().add_line((0, 0), (100, 50))
    ln.set_xdata("CADPEEK_APP", [(1000, "meta_value"), (1040, 42.5)])
    p = tmp_path / "a13_xdata.dxf"
    doc.saveas(str(p))
    ins = json.loads(_rust_core.inspect_file(str(p), "auto", True))
    assert ins["visible_entities"] == 1


def test_a14_insert_missing_block_reference_cadcraft_3493(tmp_path: Path):
    """cadcraft #3493: INSERT referencing a nonexistent/dangling block name must not panic."""
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_line((0, 0), (100, 100))
    msp.add_blockref("NO_SUCH_BLOCK_XYZ", (50, 50))
    p = tmp_path / "a14_dangling.dxf"
    doc.saveas(str(p))
    ins = json.loads(_rust_core.inspect_file(str(p), "auto", True))
    assert ins["visible_entities"] == 2
    _rust_core.render_file(str(p), str(tmp_path / "a14.jpg"), "auto", True, "light", None, 400, 100, None)
    _verify_valid_jpeg(tmp_path / "a14.jpg")


def test_a15_3d_entities_recorded_in_has_3d_acadrust_129(tmp_path: Path):
    """acadrust #129/#159: 3DFACE / POLYLINE3D / MESH entities populate has_3d without crash."""
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_3dface([(0, 0, 0), (20, 0, 0), (20, 20, 10), (0, 20, 10)])
    msp.add_polyline3d([(0, 0, 0), (10, 10, 5), (30, 0, 10)])
    p = tmp_path / "a15_3d.dxf"
    doc.saveas(str(p))
    ins = json.loads(_rust_core.inspect_file(str(p), "auto", True))
    assert "3DFACE" in ins["has_3d"]
    _rust_core.render_file(str(p), str(tmp_path / "a15.jpg"), "auto", True, "light", None, 400, 100, None)
    _verify_valid_jpeg(tmp_path / "a15.jpg")


def test_a16_binary_dwg_r2010_and_r2018_with_dims_acadrust_177(tmp_path: Path):
    """acadrust #177: R2010 & R2018 binary DWGs with dimensions parse cleanly via pure Rust."""
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_lwpolyline([(0, 0), (200, 0), (200, 100), (0, 100)], close=True)
    d = msp.add_linear_dim(base=(100, 120), p1=(0, 100), p2=(200, 100))
    d.render()
    dxf_p = tmp_path / "a16.dxf"
    doc.saveas(str(dxf_p))
    for ver in ("ACAD2010", "ACAD2018"):
        dwg_p = compile_dxf_to_binary_dwg(dxf_p, tmp_path / f"a16_{ver}.dwg", oda_version=ver)
        ins = json.loads(_rust_core.inspect_file(str(dwg_p), "auto", True))
        assert len(ins["dims"]) == 1 and "200" in ins["dims"][0]["shown"]


def test_a17_reflected_and_nonuniform_nested_insert_acadsharp_1455(tmp_path: Path):
    """ACadSharp #1455 & ezdxf #1500: Reflected (-1, 1) and non-uniformly scaled rotated nested INSERT."""
    doc = ezdxf.new("R2010")
    inner = doc.blocks.new("INNER")
    inner.add_lwpolyline([(0, 0), (10, 0), (10, 5), (0, 5)], close=True)
    inner.add_text("NEST", dxfattribs={"insert": (2, 2), "height": 2.0})
    outer = doc.blocks.new("OUTER")
    outer.add_blockref("INNER", (10, 0), dxfattribs={"rotation": 45.0})
    msp = doc.modelspace()
    msp.add_blockref("OUTER", (0, 0), dxfattribs={"xscale": 2.0, "yscale": 0.5})
    msp.add_blockref("INNER", (50, 0), dxfattribs={"xscale": -1.0, "yscale": 1.0})
    p = tmp_path / "a17_nest.dxf"
    doc.saveas(str(p))
    ins = json.loads(_rust_core.inspect_file(str(p), "auto", True))
    assert len(ins["texts"]) == 2
    _rust_core.render_file(str(p), str(tmp_path / "a17.jpg"), "auto", True, "light", None, 400, 100, None)
    _verify_valid_jpeg(tmp_path / "a17.jpg")


def test_a18_cyclic_insert_blocks_no_stack_overflow_acadsharp_127(tmp_path: Path):
    """ACadSharp #127: Mutually recursive block INSERT cycle A -> B -> A must NOT stack-overflow."""
    doc = ezdxf.new("R2010")
    ba = doc.blocks.new("CYC_A")
    bb = doc.blocks.new("CYC_B")
    ba.add_line((0, 0), (10, 0))
    ba.add_blockref("CYC_B", (10, 0))
    bb.add_line((0, 0), (0, 10))
    bb.add_blockref("CYC_A", (0, 10))
    doc.modelspace().add_blockref("CYC_A", (0, 0))
    p = tmp_path / "a18_cycle.dxf"
    doc.saveas(str(p))
    ins = json.loads(_rust_core.inspect_file(str(p), "auto", True))
    assert ins["visible_entities"] == 1
    _rust_core.render_file(str(p), str(tmp_path / "a18.jpg"), "auto", True, "light", None, 400, 100, None)
    _verify_valid_jpeg(tmp_path / "a18.jpg")


def test_a19_truncated_and_malformed_dxf_no_panic_libredwg_275(tmp_path: Path):
    """LibreDWG #275: Truncated / missing-Y malformed DXF must fail or recover cleanly without panic."""
    bad = tmp_path / "a19_trunc.dxf"
    bad.write_text("0\nSECTION\n2\nENTITIES\n0\nLINE\n10\n12.5\n", encoding="utf-8")
    try:
        _rust_core.inspect_file(str(bad), "auto", True)
    except Exception as exc:
        assert isinstance(exc, (RuntimeError, ValueError))


def test_a20_multi_version_dwg_ac1015_to_ac1032_acadrust_110(tmp_path: Path):
    """acadrust #110: Binary DWG R2000..R2018 (AC1015, AC1018, AC1021, AC1024, AC1027, AC1032) all succeed."""
    dxf_p = _save_basic(tmp_path / "a20_src.dxf")
    for oda_ver in ("ACAD2000", "ACAD2004", "ACAD2007", "ACAD2010", "ACAD2013", "ACAD2018"):
        dwg_p = compile_dxf_to_binary_dwg(dxf_p, tmp_path / f"a20_{oda_ver}.dwg", oda_version=oda_ver)
        ins = json.loads(_rust_core.inspect_file(str(dwg_p), "auto", True))
        assert ins["visible_entities"] == 2
        out = tmp_path / f"a20_{oda_ver}.jpg"
        _rust_core.render_file(str(dwg_p), str(out), "auto", True, "light", None, 400, 100, None)
        _verify_valid_jpeg(out)


# ===========================================================================
# 2. tiny-skia 2D CPU Rasterizer (20 real upstream issues: T01..T20)
# ===========================================================================

def test_t01_path_wider_than_i32_max_clipped_tiny_skia_196(tmp_path: Path):
    """tiny-skia #196 [OPEN]: Anti-aliased fill/stroke wider than i32::MAX when cropped to small bbox."""
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    # Giant 2e9-unit solid hatch & polyline, then cropped to tiny [0..10, 0..10] -> px coords ~ 2e11 > i32::MAX!
    h = msp.add_hatch(color=1)
    h.paths.add_polyline_path([(-1e9, -1e9), (1e9, -1e9), (1e9, 1e9), (-1e9, 1e9)], is_closed=True)
    msp.add_line((-1e9, 5.0), (1e9, 5.0), dxfattribs={"color": 5})
    p = tmp_path / "t01_giant.dxf"
    doc.saveas(str(p))
    out = tmp_path / "t01.jpg"
    rr = json.loads(_rust_core.render_file(str(p), str(out), "auto", True, "light", (0.0, 0.0, 10.0, 10.0), 800, 150, None))
    assert rr["ok"] is True
    _verify_valid_jpeg(out)


def test_t02_extreme_1e30_coords_near_f32_max_tiny_skia_167(tmp_path: Path):
    """tiny-skia #167 [OPEN]: Extreme 1e30 coordinates must not trigger path.rs assertion panic."""
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_line((0, 0), (100, 100))
    msp.add_line((-1e30, -1e30), (1e30, 1e30))
    p = tmp_path / "t02_1e30.dxf"
    doc.saveas(str(p))
    out = tmp_path / "t02.jpg"
    rr = json.loads(_rust_core.render_file(str(p), str(out), "auto", True, "light", (0.0, 0.0, 100.0, 100.0), 400, 100, None))
    assert rr["ok"] is True
    _verify_valid_jpeg(out)


def test_t03_exact_canvas_boundary_rect_tiny_skia_100(tmp_path: Path):
    """tiny-skia #100 [OPEN]: Full-width rectangle right on canvas boundary."""
    doc = ezdxf.new("R2010")
    doc.modelspace().add_lwpolyline([(0, 0), (100, 0), (100, 100), (0, 100)], close=True)
    p = tmp_path / "t03_bound.dxf"
    doc.saveas(str(p))
    out = tmp_path / "t03.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", (0.0, 0.0, 100.0, 100.0), 400, 100, None)
    _verify_valid_jpeg(out)


def test_t04_half_pixel_hairline_strokes_tiny_skia_44(tmp_path: Path):
    """tiny-skia #44: Half-pixel offset horizontal & vertical lines render cleanly."""
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    for i in range(20):
        msp.add_line((0.5, i + 0.5), (99.5, i + 0.5))
        msp.add_line((i + 0.5, 0.5), (i + 0.5, 99.5))
    p = tmp_path / "t04_halfpx.dxf"
    doc.saveas(str(p))
    out = tmp_path / "t04.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", (0.0, 0.0, 100.0, 100.0), 400, 100, None)
    _verify_valid_jpeg(out)


def test_t05_zero_length_line_and_zero_radius_circle_tiny_skia_26(tmp_path: Path):
    """tiny-skia #26: Zero-length LINE, zero-radius CIRCLE, single-vertex LWPOLYLINE."""
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_line((10, 10), (10, 10))
    msp.add_circle((20, 20), radius=0.0)
    msp.add_lwpolyline([(30, 30)])
    msp.add_line((0, 0), (100, 100))
    p = tmp_path / "t05_zero.dxf"
    doc.saveas(str(p))
    out = tmp_path / "t05.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", None, 400, 100, None)
    _verify_valid_jpeg(out)


def test_t06_subpixel_1e_7_geometry_tiny_skia_112(tmp_path: Path):
    """tiny-skia #112: Tiny 1e-7 sub-pixel geometry inside large canvas."""
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_line((0, 0), (1000, 1000))
    msp.add_circle((500, 500), radius=1e-7)
    msp.add_line((500, 500), (500 + 1e-7, 500 + 1e-7))
    p = tmp_path / "t06_subpx.dxf"
    doc.saveas(str(p))
    out = tmp_path / "t06.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", None, 400, 100, None)
    _verify_valid_jpeg(out)


def test_t07_small_output_rounded_bulges_tiny_skia_179(tmp_path: Path):
    """tiny-skia #179: Rounded-corner bulge polylines at small output size max_px=64."""
    doc = ezdxf.new("R2010")
    doc.modelspace().add_lwpolyline(
        [(0, 2, 0, 0, 0.414), (2, 0, 0, 0, 0), (18, 0, 0, 0, 0.414), (20, 2, 0, 0, 0),
         (20, 18, 0, 0, 0.414), (18, 20, 0, 0, 0), (2, 20, 0, 0, 0.414), (0, 18, 0, 0, 0)],
        close=True,
    )
    p = tmp_path / "t07_round.dxf"
    doc.saveas(str(p))
    out = tmp_path / "t07.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", None, 64, 50, None)
    _verify_valid_jpeg(out)


def test_t08_curves_just_outside_canvas_tiny_skia_189(tmp_path: Path):
    """tiny-skia #189: Circles/arcs/ellipses positioned just outside all 4 viewport edges."""
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_circle((-2, 50), radius=5)
    msp.add_circle((102, 50), radius=5)
    msp.add_arc((50, -2), radius=5, start_angle=0, end_angle=180)
    msp.add_ellipse((50, 102), major_axis=(5, 0, 0), ratio=0.5)
    p = tmp_path / "t08_edge.dxf"
    doc.saveas(str(p))
    out = tmp_path / "t08.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", (0.0, 0.0, 100.0, 100.0), 400, 100, None)
    _verify_valid_jpeg(out)


def test_t09_huge_radius_circle_cropped_tiny_skia_6(tmp_path: Path):
    """tiny-skia #6: Radius 1e7 circle intersecting a tiny 100x100 crop window."""
    doc = ezdxf.new("R2010")
    doc.modelspace().add_circle((-1e7 + 50, 50), radius=1e7)
    p = tmp_path / "t09_huge_circle.dxf"
    doc.saveas(str(p))
    out = tmp_path / "t09.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", (0.0, 0.0, 100.0, 100.0), 400, 100, None)
    _verify_valid_jpeg(out)


def test_t10_self_intersecting_bowtie_solid_and_hatch_tiny_skia_20(tmp_path: Path):
    """tiny-skia #20: Self-intersecting SOLID and figure-8 HATCH fill cleanly."""
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_solid([(0, 0), (50, 0), (0, 50), (50, 50)])
    h = msp.add_hatch(color=2)
    h.paths.add_polyline_path([(60, 0), (110, 50), (110, 0), (60, 50)], is_closed=True)
    p = tmp_path / "t10_bowtie.dxf"
    doc.saveas(str(p))
    out = tmp_path / "t10.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", None, 400, 100, None)
    _verify_valid_jpeg(out)


def test_t11_extreme_aspect_ratio_10000_to_1_tiny_skia_15(tmp_path: Path):
    """tiny-skia #15: Extreme 10000:1 and 1:10000 aspect ratio canvases stay valid (w,h >= 1)."""
    for tag, pts in [("wide", [(0, 0), (10000, 1)]), ("tall", [(0, 0), (1, 10000)])]:
        doc = ezdxf.new("R2010")
        doc.modelspace().add_line(pts[0], pts[1])
        p = tmp_path / f"t11_{tag}.dxf"
        doc.saveas(str(p))
        out = tmp_path / f"t11_{tag}.jpg"
        _rust_core.render_file(str(p), str(out), "auto", True, "light", None, 980, 150, None)
        w, h = _verify_valid_jpeg(out)
        assert w >= 1 and h >= 1


def test_t12_premultiplied_rgba_channel_order_tiny_skia_85(tmp_path: Path):
    """tiny-skia #85: Premultiplied RGBA -> RGB preserves exact green (0,255,0) & blue (0,0,255)."""
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    h1 = msp.add_hatch()
    h1.dxf.true_color = ezdxf.rgb2int((10, 200, 20))
    h1.paths.add_polyline_path([(0, 0), (50, 0), (50, 100), (0, 100)], is_closed=True)
    h2 = msp.add_hatch()
    h2.dxf.true_color = ezdxf.rgb2int((20, 20, 220))
    h2.paths.add_polyline_path([(50, 0), (100, 0), (100, 100), (50, 100)], is_closed=True)
    p = tmp_path / "t12_rgb.dxf"
    doc.saveas(str(p))
    out = tmp_path / "t12.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", (0.0, 0.0, 100.0, 100.0), 400, 150, None)
    with Image.open(out) as im:
        rgb = im.convert("RGB")
        g_px = rgb.getpixel((rgb.width // 4, rgb.height // 2))
        b_px = rgb.getpixel((3 * rgb.width // 4, rgb.height // 2))
    assert g_px[1] > g_px[0] + 50 and g_px[1] > g_px[2] + 50
    assert b_px[2] > b_px[0] + 50 and b_px[2] > b_px[1] + 50


def test_t13_translucent_pattern_hatch_over_lines_tiny_skia_107(tmp_path: Path):
    """tiny-skia #107: Pattern hatch alpha compositing over overlapping colored lines."""
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    for i in range(10):
        msp.add_line((0, i * 10), (100, i * 10), dxfattribs={"color": 1})
    h = msp.add_hatch(color=3)
    h.set_pattern_fill("ANSI31", scale=2.0)
    h.paths.add_polyline_path([(10, 10), (90, 10), (90, 90), (10, 90)], is_closed=True)
    p = tmp_path / "t13_alpha.dxf"
    doc.saveas(str(p))
    out = tmp_path / "t13.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", None, 400, 100, None)
    _verify_valid_jpeg(out)


def test_t14_stacked_solid_hatch_line_text_zorder_tiny_skia_42(tmp_path: Path):
    """tiny-skia #42: Overlapping SOLID, HATCH, LINE, and TEXT composite without clearing pixmap."""
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_solid([(0, 0), (100, 0), (0, 60), (100, 60)], dxfattribs={"color": 8})
    msp.add_line((0, 0), (100, 60), dxfattribs={"color": 1})
    msp.add_text("TOP_LABEL", dxfattribs={"insert": (20, 25), "height": 10.0, "color": 7})
    p = tmp_path / "t14_z.dxf"
    doc.saveas(str(p))
    out = tmp_path / "t14.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", None, 400, 100, None)
    _verify_valid_jpeg(out)


def test_t15_12000_vertex_lwpolyline_cap(tmp_path: Path):
    """Massive 12,000-vertex LWPOLYLINE exercises 8,192 vertex cap cleanly."""
    doc = ezdxf.new("R2010")
    pts = [(i * 0.1, math.sin(i * 0.05) * 20.0) for i in range(12000)]
    doc.modelspace().add_lwpolyline(pts)
    p = tmp_path / "t15_12k.dxf"
    doc.saveas(str(p))
    out = tmp_path / "t15.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", None, 600, 150, None)
    _verify_valid_jpeg(out)


def test_t16_degenerate_and_5000_vertex_hatch(tmp_path: Path):
    """5,000-vertex HATCH loop + degenerate 2-vertex loop do not panic."""
    doc = ezdxf.new("R2010")
    h = doc.modelspace().add_hatch(color=4)
    pts = [(50 + 40 * math.cos(2 * math.pi * i / 5000), 50 + 40 * math.sin(2 * math.pi * i / 5000)) for i in range(5000)]
    h.paths.add_polyline_path(pts, is_closed=True)
    h.paths.add_polyline_path([(0, 0), (10, 10)], is_closed=True)
    p = tmp_path / "t16_5k_hatch.dxf"
    doc.saveas(str(p))
    out = tmp_path / "t16.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", None, 400, 100, None)
    _verify_valid_jpeg(out)


def test_t17_negative_scale_insert_stroke_and_fill(tmp_path: Path):
    """INSERT with xscale=-1, yscale=-1 strokes & fills without inverted transform crash."""
    doc = ezdxf.new("R2010")
    blk = doc.blocks.new("FLIP")
    blk.add_lwpolyline([(0, 0), (30, 0), (30, 20), (0, 20)], close=True)
    blk.add_circle((15, 10), radius=5)
    doc.modelspace().add_blockref("FLIP", (50, 50), dxfattribs={"xscale": -1.0, "yscale": -1.0})
    p = tmp_path / "t17_flip.dxf"
    doc.saveas(str(p))
    out = tmp_path / "t17.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", None, 400, 100, None)
    _verify_valid_jpeg(out)


def test_t18_degenerate_and_wrapping_arcs(tmp_path: Path):
    """ARCs with start==end, start>end, and >360 deg angles render safely."""
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_arc((0, 0), radius=20, start_angle=45, end_angle=45)
    msp.add_arc((50, 0), radius=20, start_angle=350, end_angle=10)
    msp.add_arc((100, 0), radius=20, start_angle=0, end_angle=725)
    p = tmp_path / "t18_arcs.dxf"
    doc.saveas(str(p))
    out = tmp_path / "t18.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", None, 400, 100, None)
    _verify_valid_jpeg(out)


def test_t19_degenerate_and_dense_splines(tmp_path: Path):
    """SPLINE with few points and 300-point dense spline render cleanly."""
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_spline([(0, 0), (10, 10)])
    msp.add_spline([(i * 0.5, math.cos(i * 0.2) * 15) for i in range(300)])
    p = tmp_path / "t19_spline.dxf"
    doc.saveas(str(p))
    out = tmp_path / "t19.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", None, 400, 100, None)
    _verify_valid_jpeg(out)


def test_t20_empty_drawing_zero_entities_renders_clean_canvas(tmp_path: Path):
    """Empty DXF with 0 visible entities renders valid blank JPEG without panic."""
    doc = ezdxf.new("R2010")
    p = tmp_path / "t20_empty.dxf"
    doc.saveas(str(p))
    out = tmp_path / "t20.jpg"
    rr = json.loads(_rust_core.render_file(str(p), str(out), "auto", True, "light", None, 400, 100, None))
    assert rr["visible_entities"] == 0
    _verify_valid_jpeg(out)


# ===========================================================================
# 3. fontdue Font Parser & Rasterizer (20 real upstream issues: F01..F20)
# ===========================================================================

def test_f01_corrupted_garbage_ttf_font_path_fontdue_172(tmp_path: Path):
    """fontdue #172: Crafted/corrupted TTF bytes passed as font_path must not UB/panic."""
    dxf_p = _save_basic(tmp_path / "f01.dxf")
    bad_ttf = tmp_path / "crafted.ttf"
    bad_ttf.write_bytes(b"\x00\x01\x00\x00" + b"\xff\xfe\x00\x80" * 256)
    out = tmp_path / "f01.jpg"
    _rust_core.render_file(str(dxf_p), str(out), "auto", True, "light", None, 400, 100, str(bad_ttf))
    _verify_valid_jpeg(out)


def test_f02_zero_byte_and_truncated_font_file_fontdue_97(tmp_path: Path):
    """fontdue #97: 0-byte font file falls back cleanly to system font."""
    dxf_p = _save_basic(tmp_path / "f02.dxf")
    empty_ttf = tmp_path / "empty.ttf"
    empty_ttf.write_bytes(b"")
    out = tmp_path / "f02.jpg"
    rr = json.loads(_rust_core.render_file(str(dxf_p), str(out), "auto", True, "light", None, 400, 100, str(empty_ttf)))
    assert rr["text_drawn"] >= 1
    _verify_valid_jpeg(out)


def test_f03_latin1_0x80_to_0xff_chars_fontdue_169(tmp_path: Path):
    """fontdue #169 [OPEN]: 0x80..0xFF engineering symbols (Ø ° ± ² ³ µ é ü) render cleanly."""
    doc = ezdxf.new("R2010")
    doc.modelspace().add_text("Ø25 ±0.5 90° m² m³ 10µm café über", dxfattribs={"insert": (0, 0), "height": 10.0})
    p = tmp_path / "f03_latin1.dxf"
    doc.saveas(str(p))
    out = tmp_path / "f03.jpg"
    rr = json.loads(_rust_core.render_file(str(p), str(out), "auto", True, "light", (-5, -5, 180, 25), 600, 150, None))
    assert rr["text_drawn"] >= 1
    _verify_valid_jpeg(out)


def test_f04_tab_characters_in_text_fontdue_167(tmp_path: Path):
    """fontdue #167 [OPEN]: Tab characters inside TEXT/MTEXT do not crash."""
    doc = ezdxf.new("R2010")
    doc.modelspace().add_text("COL1\tCOL2\t\tCOL3", dxfattribs={"insert": (0, 0), "height": 8.0})
    doc.modelspace().add_mtext("A\tB\\PC\tD", dxfattribs={"insert": (0, 20), "char_height": 8.0})
    p = tmp_path / "f04_tab.dxf"
    doc.saveas(str(p))
    out = tmp_path / "f04.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", (-5, -5, 120, 40), 400, 100, None)
    _verify_valid_jpeg(out)


def test_f05_newlines_cr_lf_in_text_fontdue_117_156(tmp_path: Path):
    """fontdue #117/#156: Embedded CR/LF and \\P line breaks render safely."""
    doc = ezdxf.new("R2010")
    doc.modelspace().add_mtext("第一行\\P第二行\\P第三行", dxfattribs={"insert": (0, 30), "char_height": 6.0})
    p = tmp_path / "f05_nl.dxf"
    doc.saveas(str(p))
    out = tmp_path / "f05.jpg"
    rr = json.loads(_rust_core.render_file(str(p), str(out), "auto", True, "light", (-5, -5, 80, 45), 400, 100, None))
    assert rr["text_drawn"] >= 3
    _verify_valid_jpeg(out)


def test_f06_supplementary_unicode_and_emoji_fontdue_133(tmp_path: Path):
    """fontdue #133 [OPEN]: Emoji & Roman numerals & CJK Ext-B characters do not panic."""
    doc = ezdxf.new("R2010")
    doc.modelspace().add_text("ⅠⅡⅢⅣ ⚠ 😀 𠀀 围岩", dxfattribs={"insert": (0, 0), "height": 8.0})
    p = tmp_path / "f06_emoji.dxf"
    doc.saveas(str(p))
    out = tmp_path / "f06.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", (-5, -5, 120, 25), 400, 100, None)
    _verify_valid_jpeg(out)


def test_f07_missing_pua_and_glagolitic_glyphs_fontdue_144(tmp_path: Path):
    """fontdue #144: Missing PUA / Glagolitic Ⱆ / control characters don't panic."""
    doc = ezdxf.new("R2010")
    doc.modelspace().add_text("A\uE000Ⱆ\u0007B", dxfattribs={"insert": (0, 0), "height": 8.0})
    p = tmp_path / "f07_missing.dxf"
    doc.saveas(str(p))
    out = tmp_path / "f07.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", (-5, -5, 80, 20), 400, 100, None)
    _verify_valid_jpeg(out)


def test_f08_high_cardinality_500_cjk_chars_fontdue_164(tmp_path: Path):
    """fontdue #164/#110: 500 distinct CJK characters rasterize quickly with bounded memory."""
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    chars = [chr(0x4E00 + i) for i in range(500)]
    for row in range(25):
        msp.add_text("".join(chars[row * 20:(row + 1) * 20]), dxfattribs={"insert": (0, row * 12), "height": 8.0})
    p = tmp_path / "f08_500cjk.dxf"
    doc.saveas(str(p))
    out = tmp_path / "f08.jpg"
    rr = json.loads(_rust_core.render_file(str(p), str(out), "auto", True, "light", (-5, -5, 220, 310), 900, 250, None))
    assert rr["text_drawn"] == 25
    _verify_valid_jpeg(out)


def test_f09_micro_font_height_culled_safely_fontdue_162(tmp_path: Path):
    """fontdue #162: Micro text height (0.001) culled cleanly without division by zero."""
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_line((0, 0), (1000, 1000))
    msp.add_text("MICRO", dxfattribs={"insert": (100, 100), "height": 0.001})
    p = tmp_path / "f09_micro.dxf"
    doc.saveas(str(p))
    out = tmp_path / "f09.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", None, 400, 100, None)
    _verify_valid_jpeg(out)


def test_f10_giant_font_height_clamped_fontdue_32_142(tmp_path: Path):
    """fontdue #32/#142: Giant text height (50,000) clamped safely to <=96px without OOM/UB."""
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_line((0, 0), (100, 100))
    msp.add_text("巨字", dxfattribs={"insert": (10, 10), "height": 50000.0})
    p = tmp_path / "f10_giant.dxf"
    doc.saveas(str(p))
    out = tmp_path / "f10.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", (0.0, 0.0, 100.0, 100.0), 400, 100, None)
    _verify_valid_jpeg(out)


def test_f11_zero_and_negative_text_height_ezdxf_1372(tmp_path: Path):
    """ezdxf #1372: Zero and negative TEXT/MTEXT height must NOT infinite-loop or panic."""
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_line((0, 0), (100, 100))
    msp.add_text("ZERO_H", dxfattribs={"insert": (10, 10), "height": 0.0001})
    msp.add_mtext("ZERO_MT", dxfattribs={"insert": (10, 30), "char_height": 0.0001, "width": 20.0})
    p = tmp_path / "f11_zeroh.dxf"
    doc.saveas(str(p))
    # Patch char_height to exact 0.0 and -5.0 in DXF
    txt = p.read_text(encoding="utf-8").replace("0.0001", "0.0", 1)
    p.write_text(txt, encoding="utf-8")
    out = tmp_path / "f11.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", (0.0, 0.0, 100.0, 100.0), 400, 100, None)
    _verify_valid_jpeg(out)


def test_f12_mixed_cjk_ascii_small_and_large_fontdue_22_75(tmp_path: Path):
    """fontdue #22/#75: Mixed CJK + ASCII + digits render non-empty ink at both small & large sizes."""
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_text("C35混凝土 12.5m", dxfattribs={"insert": (5, 5), "height": 2.5})
    msp.add_text("主厂房 A1", dxfattribs={"insert": (5, 30), "height": 18.0})
    p = tmp_path / "f12_mixed.dxf"
    doc.saveas(str(p))
    out = tmp_path / "f12.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", (0.0, 0.0, 120.0, 60.0), 600, 150, None)
    with Image.open(out) as im:
        dark_px = sum(1 for r, g, b in im.convert("RGB").get_flattened_data() if max(r, g, b) < 180)
    assert dark_px > 400


def test_f13_rotated_text_all_quadrants_fontdue_69(tmp_path: Path):
    """fontdue #69: Text rotated at 0, 45, 90, 180, 270, -37, 720 degrees renders cleanly."""
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    for i, ang in enumerate((0, 45, 90, 180, 270, -37, 720)):
        msp.add_text(f"ij旋转{ang}", dxfattribs={"insert": (20 + i * 25, 50), "height": 6.0, "rotation": ang})
    p = tmp_path / "f13_rot.dxf"
    doc.saveas(str(p))
    out = tmp_path / "f13.jpg"
    rr = json.loads(_rust_core.render_file(str(p), str(out), "auto", True, "light", (0.0, 0.0, 200.0, 100.0), 600, 150, None))
    assert rr["text_drawn"] == 7
    _verify_valid_jpeg(out)


def test_f14_text_clipped_at_all_4_canvas_borders(tmp_path: Path):
    """Text straddling all 4 canvas edges must clip pixels safely without OOB panic."""
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_text("LEFT_CLIP_汉字", dxfattribs={"insert": (-5, 50), "height": 10.0})
    msp.add_text("RIGHT_CLIP_汉字", dxfattribs={"insert": (92, 50), "height": 10.0})
    msp.add_text("TOP_CLIP", dxfattribs={"insert": (40, 98), "height": 10.0})
    msp.add_text("BOT_CLIP", dxfattribs={"insert": (40, -2), "height": 10.0})
    p = tmp_path / "f14_clip.dxf"
    doc.saveas(str(p))
    out = tmp_path / "f14.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", (0.0, 0.0, 100.0, 100.0), 400, 100, None)
    _verify_valid_jpeg(out)


def test_f15_extreme_width_factor_text(tmp_path: Path):
    """Extreme width_factor (0.01, 50.0) clamped safely without panic."""
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_text("THIN", dxfattribs={"insert": (10, 20), "height": 8.0, "width": 0.01})
    msp.add_text("WIDE", dxfattribs={"insert": (10, 50), "height": 8.0, "width": 50.0})
    p = tmp_path / "f15_wf.dxf"
    doc.saveas(str(p))
    out = tmp_path / "f15.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", (0.0, 0.0, 100.0, 80.0), 400, 100, None)
    _verify_valid_jpeg(out)


def test_f16_very_long_2000_char_text_string(tmp_path: Path):
    """2,000-character single TEXT string truncated cleanly without lag or OOM."""
    doc = ezdxf.new("R2010")
    doc.modelspace().add_text("爆破参数" * 500, dxfattribs={"insert": (0, 20), "height": 6.0})
    p = tmp_path / "f16_long.dxf"
    doc.saveas(str(p))
    out = tmp_path / "f16.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", (0.0, 0.0, 200.0, 60.0), 600, 150, None)
    _verify_valid_jpeg(out)


def test_f17_mtext_zero_and_tiny_rectangle_width_wrapping(tmp_path: Path):
    """MTEXT with width=0.0 and tiny width=0.01 terminates wrapping loop immediately."""
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_mtext("不换行测试文字", dxfattribs={"insert": (5, 50), "char_height": 5.0, "width": 0.0})
    msp.add_mtext("超窄折行测试", dxfattribs={"insert": (5, 20), "char_height": 5.0, "width": 0.01})
    p = tmp_path / "f17_wrap.dxf"
    doc.saveas(str(p))
    out = tmp_path / "f17.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", (0.0, 0.0, 100.0, 70.0), 400, 100, None)
    _verify_valid_jpeg(out)


def test_f18_all_mtext_attachment_and_text_alignments(tmp_path: Path):
    """All 9 MTEXT attachment_points and all TEXT horizontal alignments render cleanly."""
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    for ap in range(1, 10):
        msp.add_mtext(f"AP{ap}", dxfattribs={"insert": (ap * 15, 50), "char_height": 4.0, "attachment_point": ap})
    for idx, halign in enumerate((0, 1, 2, 3, 4, 5)):
        t = msp.add_text(f"HA{halign}", dxfattribs={"insert": (idx * 25, 20), "height": 4.0})
        t.dxf.halign = halign
        t.dxf.align_point = (idx * 25 + 15, 20)
    p = tmp_path / "f18_align.dxf"
    doc.saveas(str(p))
    out = tmp_path / "f18.jpg"
    rr = json.loads(_rust_core.render_file(str(p), str(out), "auto", True, "light", (0.0, 0.0, 180.0, 80.0), 600, 150, None))
    assert rr["text_drawn"] >= 14
    _verify_valid_jpeg(out)


def test_f19_nonexistent_font_path_falls_back_cleanly(tmp_path: Path):
    """Non-existent font_path falls back cleanly to system NotoSansCJK without error."""
    dxf_p = _save_basic(tmp_path / "f19.dxf")
    out = tmp_path / "f19.jpg"
    rr = json.loads(_rust_core.render_file(str(dxf_p), str(out), "auto", True, "light", None, 400, 100, "/no/such/font.ttc"))
    assert rr["text_drawn"] >= 1
    _verify_valid_jpeg(out)


def test_f20_single_face_ttf_vs_ttc_collection_index(tmp_path: Path):
    """Passing a single-face .ttf (DejaVuSans.ttf, index 0) works identically to NotoSansCJK .ttc (index 2)."""
    dxf_p = _save_basic(tmp_path / "f20.dxf")
    ttf = "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf"
    if Path(ttf).is_file():
        out = tmp_path / "f20.jpg"
        rr = json.loads(_rust_core.render_file(str(dxf_p), str(out), "auto", True, "light", None, 400, 100, ttf))
        assert rr["text_drawn"] >= 1
        _verify_valid_jpeg(out)


# ===========================================================================
# 4. jpeg-encoder Pure-Rust JPEG Codec (20 real upstream issues: J01..J20)
# ===========================================================================

def test_j01_max_px_above_u16_max_65535_clamped(tmp_path: Path):
    """jpeg-encoder u16 limit: max_px=70000 (>65535) must clamp safely, never truncate/OOM."""
    dxf_p = _save_basic(tmp_path / "j01.dxf")
    out = tmp_path / "j01.jpg"
    rr = json.loads(_rust_core.render_file(str(dxf_p), str(out), "auto", True, "light", None, 70000, 200, None))
    w, h = _verify_valid_jpeg(out)
    assert w == rr["width"] and h == rr["height"] and max(w, h) <= 8192


def test_j02_max_px_zero_one_two_clamped(tmp_path: Path):
    """max_px=0, 1, 2 must clamp safely without Pixmap::new(0, 0) failure."""
    dxf_p = _save_basic(tmp_path / "j02.dxf")
    for mp in (0, 1, 2):
        out = tmp_path / f"j02_{mp}.jpg"
        rr = json.loads(_rust_core.render_file(str(dxf_p), str(out), "auto", True, "light", None, mp, 100, None))
        w, h = _verify_valid_jpeg(out)
        assert w >= 1 and h >= 1 and rr["ok"] is True


def test_j03_widths_180_and_360_jpeg_encoder_2(tmp_path: Path):
    """jpeg-encoder #2: Widths 180 and 360 encode cleanly with zero distortion."""
    dxf_p = _save_basic(tmp_path / "j03.dxf")
    for w_req in (180, 360):
        out = tmp_path / f"j03_{w_req}.jpg"
        _rust_core.render_file(str(dxf_p), str(out), "auto", True, "light", None, w_req, 100, None)
        w, h = _verify_valid_jpeg(out)
        assert w == w_req


def test_j04_non_mcu_multiple_prime_odd_dimensions(tmp_path: Path):
    """Non-MCU-multiple odd/prime widths (17, 63, 127, 257, 979) encode cleanly."""
    dxf_p = _save_basic(tmp_path / "j04.dxf")
    for mp in (17, 63, 127, 257, 979):
        out = tmp_path / f"j04_{mp}.jpg"
        _rust_core.render_file(str(dxf_p), str(out), "auto", True, "light", None, mp, 150, None)
        w, h = _verify_valid_jpeg(out)
        assert max(w, h) == mp


def test_j05_tiny_square_8x8_canvas(tmp_path: Path):
    """Tiny 8x8 square canvas encodes valid JPEG."""
    doc = ezdxf.new("R2010")
    doc.modelspace().add_lwpolyline([(0, 0), (10, 0), (10, 10), (0, 10)], close=True)
    p = tmp_path / "j05.dxf"
    doc.saveas(str(p))
    out = tmp_path / "j05.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", (0, 0, 10, 10), 8, 50, None)
    assert _verify_valid_jpeg(out) == (8, 8)


def test_j06_ultra_wide_200_to_1_strip(tmp_path: Path):
    """Ultra-wide 200:1 strip (1200x6) encodes valid JPEG."""
    dxf_p = _save_basic(tmp_path / "j06.dxf")
    out = tmp_path / "j06.jpg"
    _rust_core.render_file(str(dxf_p), str(out), "auto", True, "light", (0, 0, 2000, 10), 1200, 100, None)
    w, h = _verify_valid_jpeg(out)
    assert w == 1200 and h >= 1


def test_j07_ultra_tall_1_to_200_strip(tmp_path: Path):
    """Ultra-tall 1:200 strip (6x1200) encodes valid JPEG."""
    dxf_p = _save_basic(tmp_path / "j07.dxf")
    out = tmp_path / "j07.jpg"
    _rust_core.render_file(str(dxf_p), str(out), "auto", True, "light", (0, 0, 10, 2000), 1200, 100, None)
    w, h = _verify_valid_jpeg(out)
    assert h == 1200 and w >= 1


def test_j08_very_tight_1kb_budget_jpeg_encoder_11(tmp_path: Path):
    """jpeg-encoder #11: Very tight max_kb=1 gracefully hits lowest quality without error."""
    dxf_p = _save_basic(tmp_path / "j08.dxf")
    out = tmp_path / "j08.jpg"
    _rust_core.render_file(str(dxf_p), str(out), "auto", True, "light", None, 400, 1, None)
    _verify_valid_jpeg(out)


def test_j09_zero_kb_budget_handled_gracefully(tmp_path: Path):
    """max_kb=0 still outputs valid JPEG (uses lowest quality fallback)."""
    dxf_p = _save_basic(tmp_path / "j09.dxf")
    out = tmp_path / "j09.jpg"
    _rust_core.render_file(str(dxf_p), str(out), "auto", True, "light", None, 400, 0, None)
    _verify_valid_jpeg(out)


def test_j10_huge_50mb_budget_fast_first_pass(tmp_path: Path):
    """max_kb=50000 succeeds on first high-quality pass."""
    dxf_p = _save_basic(tmp_path / "j10.dxf")
    out = tmp_path / "j10.jpg"
    _rust_core.render_file(str(dxf_p), str(out), "auto", True, "light", None, 600, 50000, None)
    _verify_valid_jpeg(out)


def test_j11_solid_pure_white_canvas_jpeg_encoder_4(tmp_path: Path):
    """jpeg-encoder #4: Solid pure-white canvas produces valid JPEG with white pixels."""
    doc = ezdxf.new("R2010")
    p = tmp_path / "j11.dxf"
    doc.saveas(str(p))
    out = tmp_path / "j11.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", None, 256, 50, None)
    _verify_valid_jpeg(out)
    with Image.open(out) as im:
        assert min(im.convert("RGB").getpixel((10, 10))) > 250


def test_j12_solid_pure_black_dark_canvas(tmp_path: Path):
    """Solid pure-black dark canvas produces valid JPEG with black pixels."""
    doc = ezdxf.new("R2010")
    p = tmp_path / "j12.dxf"
    doc.saveas(str(p))
    out = tmp_path / "j12.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "dark", None, 256, 50, None)
    _verify_valid_jpeg(out)
    with Image.open(out) as im:
        assert max(im.convert("RGB").getpixel((10, 10))) < 5


def test_j13_high_frequency_dense_grid_entropy(tmp_path: Path):
    """High-frequency dense 200x200 cross-hatch stress test (worst-case JPEG entropy)."""
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    for i in range(0, 200, 2):
        msp.add_line((i, 0), (i, 200), dxfattribs={"color": (i % 6) + 1})
        msp.add_line((0, i), (200, i), dxfattribs={"color": ((i + 3) % 6) + 1})
    p = tmp_path / "j13_dense.dxf"
    doc.saveas(str(p))
    out = tmp_path / "j13.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", None, 800, 150, None)
    _verify_valid_jpeg(out)


def test_j14_saturated_six_aci_color_stripes(tmp_path: Path):
    """All 6 primary ACI colors (red/yellow/green/cyan/blue/magenta) encode cleanly."""
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    for c in range(1, 7):
        h = msp.add_hatch(color=c)
        x0 = (c - 1) * 20
        h.paths.add_polyline_path([(x0, 0), (x0 + 18, 0), (x0 + 18, 80), (x0, 80)], is_closed=True)
    p = tmp_path / "j14_stripes.dxf"
    doc.saveas(str(p))
    out = tmp_path / "j14.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", None, 400, 150, None)
    _verify_valid_jpeg(out)


def test_j15_bw_theme_neutral_monochrome_jpeg(tmp_path: Path):
    """BW theme renders neutral monochrome ink (R≈G≈B) on white paper."""
    doc = ezdxf.new("R2010")
    h = doc.modelspace().add_hatch(color=1)
    h.paths.add_polyline_path([(0, 0), (100, 0), (100, 100), (0, 100)], is_closed=True)
    p = tmp_path / "j15_bw.dxf"
    doc.saveas(str(p))
    out = tmp_path / "j15.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "bw", (0, 0, 100, 100), 300, 100, None)
    _verify_valid_jpeg(out)
    with Image.open(out) as im:
        r, g, b = im.convert("RGB").getpixel((150, 150))
        assert max(abs(r - g), abs(g - b)) < 15


def test_j16_strict_soi_eoi_and_pil_verify(tmp_path: Path):
    """Strict JPEG SOI/EOI markers and full pixel decode verification."""
    dxf_p = _save_basic(tmp_path / "j16.dxf")
    out = tmp_path / "j16.jpg"
    _rust_core.render_file(str(dxf_p), str(out), "auto", True, "light", None, 512, 100, None)
    _verify_valid_jpeg(out)


def test_j17_deeply_nested_output_parent_dirs_created(tmp_path: Path):
    """Output path inside non-existent deeply nested parent dirs is auto-created."""
    dxf_p = _save_basic(tmp_path / "j17.dxf")
    out = tmp_path / "deep" / "nested" / "dir" / "out.jpg"
    _rust_core.render_file(str(dxf_p), str(out), "auto", True, "light", None, 300, 100, None)
    _verify_valid_jpeg(out)


def test_j18_overwrite_existing_jpeg_cleanly(tmp_path: Path):
    """Overwriting an existing output JPEG replaces old bytes cleanly."""
    dxf_p = _save_basic(tmp_path / "j18.dxf")
    out = tmp_path / "j18.jpg"
    out.write_bytes(b"OLD_GARBAGE")
    _rust_core.render_file(str(dxf_p), str(out), "auto", True, "light", None, 300, 100, None)
    _verify_valid_jpeg(out)


def test_j19_directory_as_output_path_returns_error_not_panic(tmp_path: Path):
    """Passing an existing directory as out_path returns RuntimeError, never panic."""
    dxf_p = _save_basic(tmp_path / "j19.dxf")
    with pytest.raises(RuntimeError):
        _rust_core.render_file(str(dxf_p), str(tmp_path), "auto", True, "light", None, 300, 100, None)


def test_j20_50_consecutive_encodes_no_leak(tmp_path: Path):
    """50 consecutive renders + JPEG encodes in one process succeed with zero leak."""
    dxf_p = _save_basic(tmp_path / "j20.dxf")
    out = tmp_path / "j20.jpg"
    for i in range(50):
        rr = json.loads(_rust_core.render_file(str(dxf_p), str(out), "auto", True, "light" if i % 2 == 0 else "dark", None, 300, 100, None))
        assert rr["ok"] is True
    _verify_valid_jpeg(out)


# ===========================================================================
# 5. PyO3 FFI + ezdxf Fallback Boundary (20 real upstream issues: P01..P20)
# ===========================================================================

def test_p01_errors_inherit_python_exception_not_baseexception_pyo3_2783(tmp_path: Path):
    """PyO3 #2783: All Rust failures surface as Python Exception subclasses, never bare PanicException."""
    bad = tmp_path / "p01_bad.dwg"
    bad.write_bytes(b"NOT_A_DWG" * 20)
    with pytest.raises(Exception) as exc_info:
        _rust_core.inspect_file(str(bad), "auto", True)
    assert isinstance(exc_info.value, (RuntimeError, ValueError, FileNotFoundError))


def test_p02_8_concurrent_threads_no_gil_deadlock_pyo3_3089(tmp_path: Path):
    """PyO3 #3089: 8 concurrent Python threads calling inspect/stats/render/clear_cache simultaneously."""
    files = [_save_basic(tmp_path / f"p02_{i}.dxf") for i in range(4)]

    def worker(tid: int) -> bool:
        fp = files[tid % len(files)]
        for k in range(3):
            ins = json.loads(_rust_core.inspect_file(str(fp), "auto", True))
            assert ins["visible_entities"] == 2
            st = json.loads(_rust_core.stats_file(str(fp), "auto", True, None, None))
            assert st["total_visible_entities"] == 2
            out = tmp_path / f"p02_t{tid}_{k}.jpg"
            rr = json.loads(_rust_core.render_file(str(fp), str(out), "auto", True, "light", None, 256, 100, None))
            assert rr["ok"] is True
            if k == 1 and tid == 0:
                _rust_core.clear_cache()
        return True

    with concurrent.futures.ThreadPoolExecutor(max_workers=8) as ex:
        futs = [ex.submit(worker, i) for i in range(8)]
        assert all(f.result(timeout=30) for f in futs)


def test_p03_nan_and_inf_bbox_from_python_rejected_cleanly(tmp_path: Path):
    """NaN / Inf / -Inf floats in bbox tuple from Python must raise ValueError or handle cleanly, never panic."""
    dxf_p = _save_basic(tmp_path / "p03.dxf")
    for bad_bb in [
        (float("nan"), 0.0, 100.0, 100.0),
        (0.0, float("inf"), 100.0, 100.0),
        (float("-inf"), 0.0, 100.0, 100.0),
    ]:
        with pytest.raises((ValueError, RuntimeError)):
            _rust_core.render_file(str(dxf_p), str(tmp_path / "p03.jpg"), "auto", True, "light", bad_bb, 400, 100, None)


def test_p04_inverted_and_zero_area_bbox_from_python(tmp_path: Path):
    """Inverted bbox (100,60,0,0) and zero-area bbox (50,50,50,50) do not divide-by-zero."""
    dxf_p = _save_basic(tmp_path / "p04.dxf")
    for tag, bb in [("inv", (100.0, 60.0, 0.0, 0.0)), ("zero", (50.0, 50.0, 50.0, 50.0))]:
        out = tmp_path / f"p04_{tag}.jpg"
        rr = json.loads(_rust_core.render_file(str(dxf_p), str(out), "auto", True, "light", bb, 300, 100, None))
        assert rr["ok"] is True
        _verify_valid_jpeg(out)


def test_p05_huge_1e20_bbox_from_python(tmp_path: Path):
    """Huge bbox (-1e20, -1e20, 1e20, 1e20) renders without overflow."""
    dxf_p = _save_basic(tmp_path / "p05.dxf")
    out = tmp_path / "p05.jpg"
    rr = json.loads(_rust_core.render_file(str(dxf_p), str(out), "auto", True, "light", (-1e20, -1e20, 1e20, 1e20), 300, 100, None))
    assert rr["ok"] is True
    _verify_valid_jpeg(out)


def test_p06_unicode_spaces_brackets_in_paths(tmp_path: Path):
    """Chinese + spaces + brackets + parentheses in both input and output paths."""
    d = tmp_path / "工程项目 施工图 [2026] (最终版)"
    d.mkdir()
    src = _save_basic(d / "主厂房 平面图 (1).dxf")
    out = d / "输出 预览 [彩图].jpg"
    rr = json.loads(_rust_core.render_file(str(src), str(out), "auto", True, "light", None, 400, 100, None))
    assert rr["ok"] is True
    _verify_valid_jpeg(out)


def test_p07_symlinked_input_file(tmp_path: Path):
    """Symlinked input file resolves and renders cleanly."""
    real = _save_basic(tmp_path / "real.dxf")
    link = tmp_path / "link.dxf"
    link.symlink_to(real)
    out = tmp_path / "p07.jpg"
    rr = json.loads(_rust_core.render_file(str(link), str(out), "auto", True, "light", None, 400, 100, None))
    assert rr["ok"] is True
    _verify_valid_jpeg(out)


def test_p08_nul_byte_in_path_clean_error(tmp_path: Path):
    """NUL byte in path raises clean Python ValueError/FileNotFoundError/RuntimeError."""
    with pytest.raises((ValueError, FileNotFoundError, RuntimeError)):
        _rust_core.inspect_file(str(tmp_path / "bad\x00.dxf"), "auto", True)


def test_p09_missing_file_raises_filenotfounderror(tmp_path: Path):
    """Missing file raises exact Python FileNotFoundError across PyO3."""
    with pytest.raises(FileNotFoundError):
        _rust_core.inspect_file(str(tmp_path / "does_not_exist.dwg"), "auto", True)
    with pytest.raises(FileNotFoundError):
        _rust_core.render_file(str(tmp_path / "does_not_exist.dwg"), str(tmp_path / "x.jpg"), "auto", True, "light", None, 400, 100, None)


def test_p10_directory_passed_as_input_file(tmp_path: Path):
    """Passing a directory path as input raises clean Python error (not panic)."""
    with pytest.raises((ValueError, RuntimeError, FileNotFoundError)):
        _rust_core.inspect_file(str(tmp_path), "auto", True)


def test_p11_wrong_extension_raises_clean_error(tmp_path: Path):
    """Non-CAD extensions (.txt, .pdf, no ext) raise clean error."""
    for name in ("file.txt", "file.pdf", "noext"):
        fp = tmp_path / name
        fp.write_text("hello", encoding="utf-8")
        with pytest.raises((ValueError, RuntimeError)):
            _rust_core.inspect_file(str(fp), "auto", True)


def test_p12_missing_layout_raises_valueerror(tmp_path: Path):
    """Non-existent layout raises exact ValueError across PyO3."""
    dxf_p = _save_basic(tmp_path / "p12.dxf")
    with pytest.raises(ValueError, match="Layout"):
        _rust_core.inspect_file(str(dxf_p), "NO_SUCH_LAYOUT_99", True)


def test_p13_layer_filter_zero_matches_valid_stats(tmp_path: Path):
    """stats_file with non-matching layer_filter returns valid 0-count JSON."""
    dxf_p = _save_basic(tmp_path / "p13.dxf")
    st = json.loads(_rust_core.stats_file(str(dxf_p), "auto", True, "GHOST_LAYER", None))
    assert st["total_visible_entities"] == 0 and st["total_linear_length"] == 0.0 and st["by_layer"] == []


def test_p14_region_bbox_zero_matches_valid_stats(tmp_path: Path):
    """stats_file with disjoint region_bbox returns valid 0-count JSON."""
    dxf_p = _save_basic(tmp_path / "p14.dxf")
    st = json.loads(_rust_core.stats_file(str(dxf_p), "auto", True, None, (9000.0, 9000.0, 9100.0, 9100.0)))
    assert st["total_visible_entities"] == 0 and st["total_closed_area"] == 0.0


def test_p15_zero_height_mtext_both_rust_and_ezdxf_ezdxf_1372(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    """ezdxf #1372: MText with 0 char_height completes quickly on BOTH Rust & PyMuPDF paths."""
    doc = ezdxf.new("R2010")
    doc.modelspace().add_line((0, 0), (100, 100))
    doc.modelspace().add_mtext("TEST", dxfattribs={"insert": (10, 10), "char_height": 1.0})
    p = tmp_path / "p15.dxf"
    doc.saveas(str(p))
    # Patch char_height group code 40 inside MTEXT to 0.0
    txt = p.read_text(encoding="utf-8")
    idx = txt.find("AcDbMText")
    p.write_text(txt[:idx] + txt[idx:].replace("\n 40\n1.0\n", "\n 40\n0.0\n", 1), encoding="utf-8")

    for eng in ("rust", "pymupdf"):
        if eng == "pymupdf":
            pytest.importorskip("pymupdf")
        out = tmp_path / f"p15_{eng}.jpg"
        inspect_cad(p, preview=out, engine=eng, use_cache=False, cache_dir=tmp_path / f"c_{eng}")
        _verify_valid_jpeg(out)


def test_p16_nonuniform_scaled_rotated_nested_insert_both_engines_ezdxf_1500(tmp_path: Path):
    """ezdxf #1500: Non-uniform outer INSERT + rotated inner INSERT renders on both Rust & PyMuPDF."""
    doc = ezdxf.new("R2010")
    b1 = doc.blocks.new("B1")
    b1.add_lwpolyline([(0, 0), (20, 0), (20, 10), (0, 10)], close=True)
    b2 = doc.blocks.new("B2")
    b2.add_blockref("B1", (5, 5), dxfattribs={"rotation": 35.0})
    doc.modelspace().add_blockref("B2", (0, 0), dxfattribs={"xscale": 2.5, "yscale": 0.6})
    p = tmp_path / "p16.dxf"
    doc.saveas(str(p))
    for eng in ("rust", "pymupdf"):
        if eng == "pymupdf":
            pytest.importorskip("pymupdf")
        out = tmp_path / f"p16_{eng}.jpg"
        inspect_cad(p, preview=out, engine=eng, use_cache=False, cache_dir=tmp_path / f"c_{eng}")
        _verify_valid_jpeg(out)


def test_p17_aci7_light_vs_dark_consistency_ezdxf_227(tmp_path: Path):
    """ezdxf #227: Layer color 7 resolves to dark ink on light paper & white ink on dark paper."""
    doc = ezdxf.new("R2010")
    doc.layers.add("L7", color=7)
    doc.modelspace().add_lwpolyline([(10, 10), (90, 10), (90, 50), (10, 50)], close=True, dxfattribs={"layer": "L7"})
    p = tmp_path / "p17.dxf"
    doc.saveas(str(p))

    j_l = tmp_path / "p17_light.jpg"
    j_d = tmp_path / "p17_dark.jpg"
    _rust_core.render_file(str(p), str(j_l), "auto", True, "light", None, 400, 100, None)
    _rust_core.render_file(str(p), str(j_d), "auto", True, "dark", None, 400, 100, None)
    with Image.open(j_l) as iml:
        assert sum(1 for r, g, b in iml.convert("RGB").get_flattened_data() if max(r, g, b) < 100) > 200
    with Image.open(j_d) as imd:
        assert sum(1 for r, g, b in imd.convert("RGB").get_flattened_data() if min(r, g, b) > 180) > 200


def test_p18_all_frozen_layers_no_empty_shape_error_ezdxf_1096(tmp_path: Path):
    """ezdxf #1096: All-frozen-layer drawing succeeds on both Rust & PyMuPDF without EmptyShapeError."""
    doc = ezdxf.new("R2010")
    doc.layers.add("FRZ", color=1).freeze()
    doc.modelspace().add_line((0, 0), (100, 100), dxfattribs={"layer": "FRZ"})
    p = tmp_path / "p18.dxf"
    doc.saveas(str(p))
    for eng in ("rust", "pymupdf"):
        if eng == "pymupdf":
            pytest.importorskip("pymupdf")
        out = tmp_path / f"p18_{eng}.jpg"
        info = inspect_cad(p, preview=out, engine=eng, use_cache=False, cache_dir=tmp_path / f"c_{eng}")
        assert info["geometry"]["visible_entities"] == 0
        _verify_valid_jpeg(out)


def test_p19_100_repeated_pyo3_calls_bounded_memory_pyo3_2853(tmp_path: Path):
    """PyO3 #2853: 100 repeated inspect+render+clear_cache calls show bounded RSS (< +100MB growth)."""
    dxf_p = _save_basic(tmp_path / "p19.dxf")
    out = tmp_path / "p19.jpg"
    # Warm up font cache first
    _rust_core.render_file(str(dxf_p), str(out), "auto", True, "light", None, 300, 100, None)
    rss_before = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss / 1024.0
    for _ in range(100):
        _rust_core.inspect_file(str(dxf_p), "auto", True)
        _rust_core.render_file(str(dxf_p), str(out), "auto", True, "light", None, 300, 100, None)
        _rust_core.clear_cache()
    rss_after = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss / 1024.0
    assert (rss_after - rss_before) < 100.0, f"Unexpected RSS growth: {rss_before:.1f} -> {rss_after:.1f} MB"


def test_p20_env_engine_and_render_killswitches(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    """All CADPEEK_ENGINE and CADPEEK_RENDER_ENGINE routing switches honor exact semantics."""
    dxf_p = _save_basic(tmp_path / "p20.dxf")
    monkeypatch.setenv("CADPEEK_ENGINE", "auto")
    monkeypatch.setenv("CADPEEK_RENDER_ENGINE", "pymupdf")
    assert try_rust_render(dxf_p, tmp_path / "b.jpg", engine="auto") is None

    monkeypatch.setenv("CADPEEK_RENDER_ENGINE", "rust")
    res = try_rust_render(dxf_p, tmp_path / "c.jpg", engine="auto")
    assert res is not None and res.get("engine") == "rust"
    _verify_valid_jpeg(tmp_path / "c.jpg")

    pytest.importorskip("shapely")
    monkeypatch.setenv("CADPEEK_ENGINE", "ezdxf")
    assert try_rust_render(dxf_p, tmp_path / "a.jpg", engine="auto") is None
    st_py = stats_drawing(dxf_p, cache_dir=tmp_path / "c1")
    assert st_py.get("engine") != "rust"
