# -*- coding: utf-8 -*-
"""Phase 2 TDD test suite for cadpeek.renderer."""

from __future__ import annotations

import time
import zlib
from pathlib import Path

import pytest

ezdxf = pytest.importorskip("ezdxf")
pymupdf = pytest.importorskip("pymupdf")
from ezdxf.addons import acadctb
pytest.importorskip("PIL")
from PIL import Image

from cadpeek.renderer import (
    DARK_INK,
    add_coord_grid_ruler,
    contrast_ratio_on_white,
    darken_doc_for_white_paper,
    norm_to_world,
    parse_ctb,
    pdf_bytes_to_jpg,
    pdf_bytes_to_jpg_regions,
    record_layout_pymupdf,
    relative_luminance,
    render_layout,
    replay_region_to_pdf_bytes,
    wcag_darken_rgb,
    world_to_norm,
)


def test_wcag_darken_rgb_preserves_dark_and_darkens_light_hues():
    # Dark colors stay intact
    assert wcag_darken_rgb((0, 0, 255)) == (0, 0, 255)
    assert wcag_darken_rgb((10, 78, 182)) == (10, 78, 182)
    assert wcag_darken_rgb(DARK_INK) == DARK_INK

    # Near-white TrueColor maps to crisp DARK_INK
    assert wcag_darken_rgb((245, 245, 240)) == DARK_INK
    assert wcag_darken_rgb((255, 255, 255)) == DARK_INK

    # Light ACI colors across ALL 1..255 must achieve >= 2.6:1 contrast on white
    for aci in range(1, 256):
        rgb = tuple(ezdxf.colors.aci2rgb(aci))
        darkened = wcag_darken_rgb(rgb)
        assert contrast_ratio_on_white(darkened) >= 2.6, f"ACI {aci} failed contrast: {darkened}"
        assert relative_luminance(darkened) <= 0.42

    # Hue preservation checks:
    # ACI 51 (255, 255, 127) -> r == g > b
    y51 = wcag_darken_rgb(tuple(ezdxf.colors.aci2rgb(51)))
    assert y51[0] == y51[1] > y51[2]
    # ACI 4 cyan (0, 255, 255) -> g == b > r == 0
    c4 = wcag_darken_rgb(tuple(ezdxf.colors.aci2rgb(4)))
    assert c4[0] == 0 and c4[1] == c4[2] > 0
    # Pink (255, 192, 203) -> r > b > g
    pink = wcag_darken_rgb((255, 192, 203))
    assert pink[0] > pink[2] > pink[1]


def test_darken_doc_for_white_paper_aci_truecolor_wipeout_mtext_ctb():
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()

    # Yellow ACI 2 and light yellow ACI 51
    e_y2 = msp.add_line((0, 0), (10, 0), dxfattribs={"color": 2})
    e_y51 = msp.add_line((0, 2), (10, 2), dxfattribs={"color": 51})
    # Near-white TrueColor
    e_nw = msp.add_line((0, 4), (10, 4))
    e_nw.rgb = (245, 245, 240)
    # Dark blue stays untouched
    e_blue = msp.add_line((0, 6), (10, 6), dxfattribs={"color": 5})
    # WIPEOUT must remain untouched
    wo = msp.add_wipeout([(0, 0), (5, 0), (5, 5), (0, 5)], dxfattribs={"color": 7})
    # MTEXT inline white color codes
    mt = msp.add_mtext(r"\C7;Title \c16777215;Sub", dxfattribs={"color": 7})
    # Layer with ACI 7 and ACI 2
    ly_light = doc.layers.add("YELLOW_LY", color=2)
    # ACI 1 remapped via CTB to light yellow + 0.35mm lineweight
    e_red_ctb = msp.add_line((0, 8), (10, 8), dxfattribs={"color": 1})

    ctb_map = {
        1: {"rgb": (255, 255, 140), "lineweight_mm": 0.35, "grayscale": False, "screen": 100}
    }
    darken_doc_for_white_paper(doc, ctb_map=ctb_map)

    assert contrast_ratio_on_white(e_y2.rgb) >= 2.6
    assert contrast_ratio_on_white(e_y51.rgb) >= 2.6
    assert e_nw.rgb == DARK_INK
    assert not e_blue.dxf.hasattr("true_color")
    assert not wo.dxf.hasattr("true_color")
    assert wo.dxf.color == 7
    assert r"\C7;" not in mt.text and r"\c16777215;" not in mt.text
    assert r"\C0;" in mt.text and r"\c0;" in mt.text
    assert contrast_ratio_on_white(ly_light.rgb) >= 2.6
    # CTB applied before contrast safeguard: ACI 1 became darkened yellow, not red!
    assert e_red_ctb.rgb[0] == e_red_ctb.rgb[1] > e_red_ctb.rgb[2]
    assert contrast_ratio_on_white(e_red_ctb.rgb) >= 2.6
    assert e_red_ctb.dxf.lineweight == 35


def test_parse_ctb_compressed_plaintext_and_invalid(tmp_path: Path):
    # 1. Compressed CTB written via ezdxf.addons.acadctb
    ctb_bin = tmp_path / "sample.ctb"
    styles = acadctb.new_ctb()
    styles[2].color = (255, 255, 0)
    styles[2].set_lineweight(0.35)
    styles[5].grayscale = True
    styles.save(str(ctb_bin))

    parsed = parse_ctb(ctb_bin)
    assert 2 in parsed
    assert parsed[2]["rgb"] == (255, 255, 0)
    assert pytest.approx(parsed[2]["lineweight_mm"], abs=0.02) == 0.35
    assert parsed[5]["grayscale"] is True

    # 2. Plain-text CTB
    ctb_txt = tmp_path / "plain.ctb"
    raw = ctb_bin.read_bytes()
    idx = raw.find(b"\x78\x9c")
    assert idx != -1
    plain_body = zlib.decompress(raw[idx:]).rstrip(b"\x00").decode("utf-8")
    ctb_txt.write_text(plain_body, encoding="utf-8")
    parsed_txt = parse_ctb(ctb_txt)
    assert parsed_txt[2]["rgb"] == (255, 255, 0)

    # 3. Invalid binary / unknown / missing file returns {} gracefully
    bad_file = tmp_path / "garbage.ctb"
    bad_file.write_bytes(b"\x00\xff\xfe\xfaNOT_A_CTB_FILE" * 10)
    assert parse_ctb(bad_file) == {}
    assert parse_ctb(tmp_path / "nonexistent.ctb") == {}


def test_world_norm_roundtrip_and_clamping():
    view_bbox = {"xmin": 100.0, "ymin": 200.0, "xmax": 500.0, "ymax": 400.0}

    # Canonical [0..1] top-left origin: y_norm=0 <-> ymax, y_norm=1 <-> ymin
    assert world_to_norm((100.0, 400.0), view_bbox) == pytest.approx((0.0, 0.0))
    assert world_to_norm((500.0, 200.0), view_bbox) == pytest.approx((1.0, 1.0))
    assert norm_to_world((0.0, 0.0), view_bbox) == pytest.approx((100.0, 400.0))
    assert norm_to_world((1.0, 1.0), view_bbox) == pytest.approx((500.0, 200.0))

    # Legacy 0..1000 compatibility via scale=1000.0 and auto-normalizing norm_to_world
    assert world_to_norm((500.0, 200.0), view_bbox, scale=1000.0) == pytest.approx((1000.0, 1000.0))
    assert norm_to_world((1000.0, 1000.0), view_bbox) == pytest.approx((500.0, 200.0))

    # Box round-trip (top-left quadrant in norm -> top-left quadrant in CAD)
    world_box = (140.0, 260.0, 320.0, 380.0)
    norm_box = world_to_norm(world_box, view_bbox)
    assert norm_box == pytest.approx((0.1, 0.1, 0.55, 0.7))
    assert norm_to_world(norm_box, view_bbox) == pytest.approx(world_box)
    norm_box_1000 = world_to_norm(world_box, view_bbox, scale=1000.0)
    assert norm_box_1000 == pytest.approx((100.0, 100.0, 550.0, 700.0))
    assert norm_to_world(norm_box_1000, view_bbox) == pytest.approx(world_box)

    # Out-of-range clamping for both [0..1] (negative lower bound) and legacy 0..1000 inputs
    assert norm_to_world((-0.2, -0.1, 1.0, 1.0), view_bbox) == pytest.approx((100.0, 200.0, 500.0, 400.0))
    assert norm_to_world((-50.0, -20.0, 1200.0, 1500.0), view_bbox) == pytest.approx(
        (100.0, 200.0, 500.0, 400.0)
    )


def test_high_entity_crop_preserves_hatch_dashed_line_and_block(tmp_path: Path):
    doc = ezdxf.new("R2010", setup=True)
    msp = doc.modelspace()

    # >62,000 dummy POINT entities far outside target box (0,0)-(100,100)
    for i in range(62005):
        msp.add_point((10000.0 + (i % 500) * 10.0, 10000.0 + (i // 500) * 10.0))

    # Target entities inside (0, 0, 100, 100):
    # 1. Dashed LINE
    dashed_line = msp.add_line(
        (5, 50), (95, 50), dxfattribs={"linetype": "DASHED", "ltscale": 5.0, "color": 1}
    )
    # 2. HATCH (solid fill + pattern fill inside target box)
    hatch = msp.add_hatch(color=3)
    hatch.paths.add_polyline_path([(10, 10), (40, 10), (40, 40), (10, 40)], is_closed=True)
    pattern_hatch = msp.add_hatch(color=4)
    pattern_hatch.set_pattern_fill("ANSI31", scale=2.5)
    pattern_hatch.paths.add_polyline_path([(10, 55), (40, 55), (40, 85), (10, 85)], is_closed=True)
    # 3. INSERT block with circle + line inside
    blk = doc.blocks.new("VALVE_SYM")
    blk.add_circle((0, 0), 8, dxfattribs={"color": 5})
    blk.add_line((-8, 0), (8, 0), dxfattribs={"color": 5})
    insert = msp.add_blockref("VALVE_SYM", (70, 25))

    target_handles = {
        dashed_line.dxf.handle,
        hatch.dxf.handle,
        pattern_hatch.dxf.handle,
        insert.dxf.handle,
    }

    t0 = time.perf_counter()
    rec = record_layout_pymupdf(
        doc,
        msp,
        theme="color",
        vis_count=62010,
        spatial_handles=target_handles,
    )
    pdf_bytes = replay_region_to_pdf_bytes(rec, target_bbox=(0, 0, 100, 100), output_layers=True)
    elapsed = time.perf_counter() - t0
    assert elapsed < 2.0, f"Spatial-filtered crop took too long: {elapsed:.2f}s"

    # Inspect PDF vector drawings: must have BOTH filled hatch AND multiple dashed segments AND block circle
    pdf_doc = pymupdf.open(stream=pdf_bytes, filetype="pdf")
    drawings = pdf_doc[0].get_drawings()
    pdf_doc.close()

    has_fill = any(d.get("fill") is not None for d in drawings)
    line_segments = sum(len(d.get("items", [])) for d in drawings if d.get("fill") is None)
    assert has_fill, "Hatch was downgraded/omitted in spatial crop mode!"
    # Solid line would be 1 item; DASHED + block circle + block line yields many segments
    assert line_segments >= 8, f"Expected dashed line + block geometry, got {line_segments} segments"

    # Export JPG via pdf_bytes_to_jpg and DisplayList multi-slice via pdf_bytes_to_jpg_regions
    crop_jpg = tmp_path / "crop.jpg"
    pdf_bytes_to_jpg(pdf_bytes, crop_jpg, max_px=600, max_kb=98)
    assert crop_jpg.exists() and crop_jpg.stat().st_size > 1000

    slice_paths = pdf_bytes_to_jpg_regions(
        pdf_bytes,
        [
            (pymupdf.Rect(0, 0, 200, 150), tmp_path / "q1.jpg"),
            (pymupdf.Rect(200, 0, 420, 297), tmp_path / "q2.jpg"),
        ],
        max_px=400,
        max_kb=80,
    )
    assert len(slice_paths) == 2
    for sp in slice_paths:
        assert sp.exists() and sp.stat().st_size > 500


def test_add_coord_grid_ruler_produces_legible_jpeg(tmp_path: Path):
    img_path = tmp_path / "grid_test.jpg"
    Image.new("RGB", (800, 600), (255, 255, 255)).save(img_path, "JPEG", quality=90)

    view_bbox = {"xmin": 0.0, "ymin": 0.0, "xmax": 400.0, "ymax": 300.0}
    out = add_coord_grid_ruler(img_path, view_bbox, divisions=4)
    assert out == img_path
    assert img_path.exists()

    with Image.open(img_path) as im:
        assert im.format == "JPEG"
        assert im.size == (800, 600)
        # Verify grid & ruler pixels were actually drawn (image is no longer pure white)
        extrema = im.getextrema()
        assert any(lo < 245 for lo, _ in extrema)


def test_render_layout_with_spatial_handles_and_coord_grid(tmp_path: Path):
    doc = ezdxf.new("R2010", setup=True)
    msp = doc.modelspace()
    ln = msp.add_line((10, 10), (90, 90), dxfattribs={"color": 2})
    out_jpg = tmp_path / "rendered.jpg"
    render_layout(
        doc,
        msp,
        out_jpg,
        fmt="jpg",
        theme="color",
        bbox=(0, 0, 100, 100),
        vis_count=70000,
        spatial_handles={ln.dxf.handle},
        coord_grid=True,
    )
    assert out_jpg.exists() and out_jpg.stat().st_size > 500


def test_darken_only_handles_and_macro_lod_vs_crop_fidelity():
    doc = ezdxf.new("R2010", setup=True)
    doc.layers.add("WALL", color=2)  # light yellow layer
    msp = doc.modelspace()

    # Target block + entities in crop
    blk = doc.blocks.new("TARGET_BLK")
    blk_ln = blk.add_line((0, 0), (20, 0), dxfattribs={"color": 51})
    ins = msp.add_blockref("TARGET_BLK", (10, 10), dxfattribs={"layer": "WALL"})
    dashed = msp.add_line((5, 50), (95, 50), dxfattribs={"linetype": "DASHED", "ltscale": 4.0, "color": 1})
    hatch = msp.add_hatch(color=3)
    hatch.paths.add_polyline_path([(10, 15), (40, 15), (40, 45), (10, 45)], is_closed=True)

    # Unrelated outside light-yellow entity that must NOT be darkened when only_handles is set
    outside_ln = msp.add_line((5000, 5000), (5010, 5000), dxfattribs={"color": 2})

    crop_handles = {ins.dxf.handle, dashed.dxf.handle, hatch.dxf.handle}
    darken_doc_for_white_paper(doc, only_handles=crop_handles)

    assert not outside_ln.dxf.hasattr("true_color")
    assert contrast_ratio_on_white(blk_ln.rgb) >= 2.6
    assert contrast_ratio_on_white(doc.layers.get("WALL").rgb) >= 2.6

    # 1) Crop fidelity: preserve_hatch_and_lines=True keeps fill + dashed segments + INSERT block
    rec_crop = record_layout_pymupdf(
        doc,
        msp,
        theme="color",
        vis_count=120000,
        spatial_handles=crop_handles,
        preserve_hatch_and_lines=True,
    )
    pdf_crop = replay_region_to_pdf_bytes(rec_crop, target_bbox=(0, 0, 100, 100), inplace=True)
    d_crop = pymupdf.open(stream=pdf_crop, filetype="pdf")
    crop_drawings = d_crop[0].get_drawings()
    d_crop.close()
    assert any(d.get("fill") not in (None, (1.0, 1.0, 1.0)) for d in crop_drawings)
    crop_segs = sum(len(d.get("items", [])) for d in crop_drawings if d.get("fill") is None)
    assert crop_segs >= 4

    # 2) Macro LOD overview: preserve_hatch_and_lines=False ignores hatch & uses solid lines
    rec_macro = record_layout_pymupdf(
        doc,
        msp,
        theme="color",
        vis_count=120000,
        spatial_handles=crop_handles,
        preserve_hatch_and_lines=False,
    )
    pdf_macro = replay_region_to_pdf_bytes(rec_macro, target_bbox=(0, 0, 100, 100), output_layers=False, inplace=True)
    d_macro = pymupdf.open(stream=pdf_macro, filetype="pdf")
    macro_drawings = d_macro[0].get_drawings()
    d_macro.close()
    assert not any(d.get("fill") not in (None, (1.0, 1.0, 1.0)) for d in macro_drawings)
    macro_segs = sum(len(d.get("items", [])) for d in macro_drawings if d.get("fill") is None)
    assert macro_segs < crop_segs
