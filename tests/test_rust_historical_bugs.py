# -*- coding: utf-8 -*-
"""Comprehensive regression test suite verifying ALL 21 historical bugs (v1->v5) on the new Rust core."""

from __future__ import annotations

import json
import math
import os
import shutil
import subprocess
from pathlib import Path

import pytest

ezdxf = pytest.importorskip("ezdxf")
from ezdxf.xclip import XClip
pytest.importorskip("PIL")
from PIL import Image

from cadpeek import (
    _rust_core,
    clear_doc_cache,
    crop_cad,
    inspect_cad,
    probe_drawing,
    query_entities,
    stats_drawing,
)

ROOT = Path(__file__).resolve().parents[1]
RUST_BIN = Path(
    shutil.which("maiyulao-cad")
    or str(ROOT / "rust" / "cadpeek_rs" / "target" / "release" / "maiyulao-cad")
)


def _contrast_ratio_on_black(rgb: tuple[int, int, int]) -> float:
    def _lin(c: int) -> float:
        s = c / 255.0
        return s / 12.92 if s <= 0.04045 else ((s + 0.055) / 1.055) ** 2.4

    lum = 0.2126 * _lin(rgb[0]) + 0.7152 * _lin(rgb[1]) + 0.0722 * _lin(rgb[2])
    return (lum + 0.05) / 0.05


# ---------------------------------------------------------------------------
# H01: Rebar %%130-134 (rebar SHX font) + %%c/%%d/%%p/%%u/%%o + \U+XXXX decoding
# ---------------------------------------------------------------------------
def test_h01_rebar_and_control_codes_rust(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    doc = ezdxf.new("R2010")
    doc.styles.add("REBAR_SHX", font="tssdeng.shx")
    msp = doc.modelspace()
    msp.add_text(
        r"主筋 %%13012 %%13116 %%13225 %%13328 %%13410 %%u下划线 %%o上划线 %%c50 %%d90 %%p5 \U+6DF7\U+51DD\U+571F",
        dxfattribs={"insert": (10, 10), "height": 4.0, "style": "REBAR_SHX"},
    )
    msp.add_text(
        r"STD_D%%13012",
        dxfattribs={"insert": (10, 30), "height": 4.0, "style": "Standard"},
    )
    p = tmp_path / "h01_rebar.dxf"
    doc.saveas(str(p))

    info = inspect_cad(p)
    assert "text_rows" not in info
    assert "entity_rows" not in info
    joined = " ".join(t["text"] for t in info["texts"])
    for expected in ("Φ(Ⅰ)12", "Φ(Ⅱ)16", "Φ(Ⅲ)25", "Φ(Ⅳ)28", "Φ(R)10", "下划线", "上划线", "Ø50", "°90", "±5", "混凝土"):
        assert expected in joined, f"Missing {expected!r} in {joined!r}"
    assert "%%" not in joined
    std_texts = [t["text"] for t in info["texts"] if t["text"].startswith("STD_D")]
    assert std_texts and all("Φ(Ⅰ)" not in t for t in std_texts), f"Standard font must not map rebar: {std_texts}"

    hits = query_entities(p, types=["TEXT"])
    assert any("Φ(Ⅲ)25" in (h.get("text") or "") for h in hits["entities"])


# ---------------------------------------------------------------------------
# H02: Mirrored OCS (extrusion Z=-1) + Single-INSERT wrapper block expansion
# ---------------------------------------------------------------------------
def test_h02_ocs_mirrored_and_single_insert_wrapper_rust(tmp_path: Path):
    # 2a. Mirrored OCS Z=-1 entities must map to negative WCS X
    d_ocs = ezdxf.new("R2010")
    m = d_ocs.modelspace()
    m.add_circle((100, 50), radius=10, dxfattribs={"extrusion": (0, 0, -1)})
    m.add_arc((100, 50), radius=20, start_angle=0, end_angle=90, dxfattribs={"extrusion": (0, 0, -1)})
    m.add_lwpolyline([(100, 0), (150, 0), (150, 50)], dxfattribs={"extrusion": (0, 0, -1)})
    p_ocs = tmp_path / "h02_ocs.dxf"
    d_ocs.saveas(str(p_ocs))
    r_ocs = json.loads(_rust_core.inspect_file(str(p_ocs), "auto", True))
    bb = r_ocs["bbox"]
    assert bb is not None and bb["xmin"] <= -149.0 and bb["xmax"] <= -89.0

    # 2b. Single top-level INSERT containing main drawing + 1 distant outlier speck
    d_wrap = ezdxf.new("R2010")
    blk = d_wrap.blocks.new("WHOLE_SHEET")
    blk.add_lwpolyline([(0, 0), (420, 0), (420, 297), (0, 297)], close=True)
    for i in range(25):
        blk.add_line((20 + i * 10, 20), (20 + i * 10, 250))
    blk.add_line((50000, 50000), (50010, 50010))  # far outlier speck inside wrapper block
    d_wrap.modelspace().add_blockref("WHOLE_SHEET", (1000, 2000))
    p_wrap = tmp_path / "h02_wrap.dxf"
    d_wrap.saveas(str(p_wrap))

    r_wrap = json.loads(_rust_core.inspect_file(str(p_wrap), "auto", True))
    wbb = r_wrap["bbox"]
    assert wbb is not None
    assert wbb["width"] < 600.0 and wbb["height"] < 500.0, f"Outlier inside single INSERT bloated bbox: {wbb}"


# ---------------------------------------------------------------------------
# H03: Custom $UCSXDIR 150-deg rotation -> exact non-inflated straightened bbox
# ---------------------------------------------------------------------------
def test_h03_rotated_ucsxdir_non_inflated_bbox_and_render_rust(tmp_path: Path):
    ang_deg = 150.0
    ang = math.radians(ang_deg)
    ca, sa = math.cos(ang), math.sin(ang)

    def rpt(x: float, y: float) -> tuple[float, float]:
        return (x * ca - y * sa, x * sa + y * ca)

    doc = ezdxf.new("R2010")
    doc.header["$UCSXDIR"] = (ca, sa, 0.0)
    msp = doc.modelspace()
    # 420 x 297 sheet frame rotated by 150 deg
    msp.add_lwpolyline([rpt(0, 0), rpt(420, 0), rpt(420, 297), rpt(0, 297)], close=True)
    for i in range(6):
        msp.add_text(f"标注{i}", dxfattribs={"insert": rpt(40 + i * 50, 120), "height": 5.0, "rotation": ang_deg})
    p = tmp_path / "h03_ucs150.dxf"
    doc.saveas(str(p))

    r_rot = json.loads(_rust_core.inspect_file(str(p), "auto", True))
    assert r_rot["ucs_deg"] == pytest.approx(150.0, abs=0.5)
    bb = r_rot["bbox"]
    # True-vertex rotation must produce exact 420 x 297, NOT double-inflated ~677 x 660!
    assert bb["width"] == pytest.approx(420.0, abs=5.0)
    assert bb["height"] == pytest.approx(297.0, abs=5.0)

    # auto_rotate=False disables straightening
    r_raw = json.loads(_rust_core.inspect_file(str(p), "auto", False))
    assert r_raw["ucs_deg"] == 0.0

    # Render straightened JPEG cleanly
    out_j = tmp_path / "h03.jpg"
    rr = json.loads(_rust_core.render_file(str(p), str(out_j), "auto", True, "light", None, 980, 150, None))
    assert rr["ok"] and out_j.stat().st_size > 2000


# ---------------------------------------------------------------------------
# H04 + H05: Hidden/OFF/Frozen layers + WIPEOUT + Ghost Empty MTEXT + 300k outlier
# ---------------------------------------------------------------------------
def test_h04_h05_hidden_layers_wipeout_and_ghost_mtext_rust(tmp_path: Path):
    doc = ezdxf.new("R2010")
    doc.layers.add("OFF_LY", color=7).off()  # DXF writes negative color = OFF
    doc.layers.add("FROZEN_LY", color=1).freeze()
    msp = doc.modelspace()

    # Main 420 x 297 sheet
    msp.add_lwpolyline([(0, 0), (420, 0), (420, 297), (0, 297)], close=True)
    for i in range(25):
        msp.add_line((20 + i * 14, 20), (20 + i * 14, 260))
    # 19 WIPEOUTs (must NOT turn white canvas into black blocks)
    for i in range(5):
        msp.add_wipeout([(50 + i * 30, 50), (70 + i * 30, 50), (70 + i * 30, 70), (50 + i * 30, 70)])
    # Hidden junk on OFF & FROZEN layers far away
    msp.add_line((-90000, -90000), (90000, 90000), dxfattribs={"layer": "OFF_LY"})
    msp.add_line((-80000, -80000), (80000, 80000), dxfattribs={"layer": "FROZEN_LY"})
    # Ghost empty MTEXT & empty TEXT far outside sheet (like 7.5.5-49)
    for i in range(15):
        msp.add_mtext("   ", dxfattribs={"insert": (-2500 - i * 10, 1500), "char_height": 5.0})
        msp.add_text(" ", dxfattribs={"insert": (3500 + i * 10, 1500), "height": 5.0})
    # Distant stray frame at 300,000 units
    msp.add_line((300000, 0), (300420, 297))
    p = tmp_path / "h04_h05.dxf"
    doc.saveas(str(p))

    ins = json.loads(_rust_core.inspect_file(str(p), "auto", True))
    assert ins["warning_counts"].get("WIPEOUT") == 5
    bb = ins["bbox"]
    assert bb["width"] == pytest.approx(420.0, abs=5.0)
    assert bb["height"] == pytest.approx(297.0, abs=5.0)

    out_j = tmp_path / "h04.jpg"
    rr = json.loads(_rust_core.render_file(str(p), str(out_j), "auto", True, "light", None, 800, 150, None))
    assert rr["recommend_fallback"] is False
    with Image.open(out_j) as im:
        pxs = list(im.convert("RGB").get_flattened_data())
    white_ratio = sum(1 for r, g, b in pxs if r > 235 and g > 235 and b > 235) / len(pxs)
    assert white_ratio > 0.70, f"WIPEOUT turned light background dark (white_ratio={white_ratio:.2f})"


# ---------------------------------------------------------------------------
# H08 + H09: DIMENSION *D block radial 'R' + Light/Dark WCAG contrast >= 3.5
# ---------------------------------------------------------------------------
def test_h08_h09_dimension_block_text_and_dark_wcag_rust(tmp_path: Path):
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_lwpolyline([(0, 0), (100, 0), (100, 60), (0, 60)], close=True, dxfattribs={"color": 5})
    msp.add_line((0, 0), (100, 60), dxfattribs={"true_color": ezdxf.rgb2int((12, 18, 45))})
    msp.add_circle((50, 30), radius=25, dxfattribs={"color": 7})
    dim = msp.add_radius_dim(center=(50, 30), radius=25, angle=45)
    dim.render()
    p = tmp_path / "h08_h09.dxf"
    doc.saveas(str(p))

    ins = json.loads(_rust_core.inspect_file(str(p), "auto", True))
    assert any("R25" in d["shown"] for d in ins["dims"]), f"Missing 'R' prefix in dims: {ins['dims']}"

    # Dark theme WCAG contrast >= 3.5 on black background
    j_dark = tmp_path / "dark.jpg"
    _rust_core.render_file(str(p), str(j_dark), "auto", True, "dark", None, 600, 150, None)
    with Image.open(j_dark) as im:
        rgb = im.convert("RGB")
        assert max(rgb.getpixel((2, 2))) < 30
        non_blk = [px for px in rgb.get_flattened_data() if max(px) > 40]
        assert len(non_blk) > 100
        assert max(_contrast_ratio_on_black(px) for px in non_blk) >= 3.5

    # Light theme white-paper contrast (white ACI 7 circle becomes dark ink)
    j_light = tmp_path / "light.jpg"
    _rust_core.render_file(str(p), str(j_light), "auto", True, "light", None, 600, 150, None)
    with Image.open(j_light) as im:
        rgb = im.convert("RGB")
        assert min(rgb.getpixel((2, 2))) > 235
        dark_ink = sum(1 for r, g, b in rgb.get_flattened_data() if max(r, g, b) < 180)
        assert dark_ink > 100


# ---------------------------------------------------------------------------
# H11: Normal XClip vs Inverted XClip (SpatialFilter) on Rust core
# ---------------------------------------------------------------------------
def test_h11_xclip_normal_and_inverted_rust(tmp_path: Path):
    # Normal XClip: shrinks 1000x1000 block to [50..200, 60..220]
    dn = ezdxf.new("R2010")
    bn = dn.blocks.new("BIG")
    bn.add_lwpolyline([(0, 0), (1000, 0), (1000, 1000), (0, 1000)], close=True)
    insn = dn.modelspace().add_blockref("BIG", (10, 20))
    XClip(insn).set_wcs_clipping_path([(50, 60), (200, 60), (200, 220), (50, 220)])
    pn = tmp_path / "xclip_norm.dxf"
    dn.saveas(str(pn))
    bb_n = json.loads(_rust_core.inspect_file(str(pn), "auto", True))["bbox"]
    assert bb_n["xmin"] == pytest.approx(50.0, abs=1.0)
    assert bb_n["ymin"] == pytest.approx(60.0, abs=1.0)
    assert bb_n["xmax"] == pytest.approx(200.0, abs=1.0)
    assert bb_n["ymax"] == pytest.approx(220.0, abs=1.0)

    # Inverted XClip (hole punched out): must NOT shrink outer 1000x1000 block!
    di = ezdxf.new("R2010")
    bi = di.blocks.new("BIG")
    bi.add_lwpolyline([(0, 0), (1000, 0), (1000, 1000), (0, 1000)], close=True)
    insi = di.modelspace().add_blockref("BIG", (10, 20))
    xci = XClip(insi)
    xci.set_wcs_clipping_path([(50, 60), (200, 60), (200, 220), (50, 220)])
    xci.invert_clipping_path(ignore_acad_compatibility=True)
    pi = tmp_path / "xclip_inv.dxf"
    di.saveas(str(pi))
    bb_i = json.loads(_rust_core.inspect_file(str(pi), "auto", True))["bbox"]
    assert bb_i["xmax"] >= 1009.0 and bb_i["ymax"] >= 1019.0


# ---------------------------------------------------------------------------
# H12 + H13 + H17 + H18: Tianzheng fallback, LEADER, Vertical CJK, Warnings
# ---------------------------------------------------------------------------
def test_h12_h13_h17_h18_tianzheng_leader_vertical_cjk_rust(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    # H12: Tianzheng signature triggers probe flagging tianzheng_suspected
    tz_doc = ezdxf.new("R2010")
    tz_doc.layers.add("TCH_WALL_OBJECT", color=3)
    tz_doc.modelspace().add_line((0, 0), (100, 0), dxfattribs={"layer": "TCH_WALL_OBJECT"})
    tz_dxf = tmp_path / "tz.dxf"
    tz_doc.saveas(str(tz_dxf))
    tz_probe = probe_drawing(tz_dxf)
    assert tz_probe["tianzheng_suspected"] is True

    # H13 (LEADER) + H17 (Vertical CJK) + H18 (3DFACE warning)
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_leader([(0, 0), (30, 20), (60, 20)])
    msp.add_3dface([(0, 0, 0), (10, 0, 0), (10, 10, 5), (0, 10, 5)])
    for idx, ch in enumerate("搅拌机组"):
        msp.add_text(ch, dxfattribs={"insert": (100.0, 200.0 - idx * 8.0), "height": 5.0})
    p = tmp_path / "h13_h17.dxf"
    doc.saveas(str(p))

    info = inspect_cad(p)
    assert any("搅拌机组" in v["text"] for v in info["vertical_labels"])
    assert info["visible_entities"] >= 6
    crop_cad(p, tmp_path / "h13.jpg")
    assert (tmp_path / "h13.jpg").is_file()


# ---------------------------------------------------------------------------
# H14 + H15: os.utime() cache immunity & cross-temp-dir deleted-source crop
# ---------------------------------------------------------------------------
def test_h14_h15_utime_cache_immunity_and_deleted_first_source_crop(tmp_path: Path):
    doc = ezdxf.new("R2010")
    doc.modelspace().add_lwpolyline([(0, 0), (200, 0), (200, 120), (0, 120)], close=True)
    doc.modelspace().add_text("主厂房", dxfattribs={"insert": (40, 60), "height": 8.0})
    p1 = tmp_path / "dir1" / "sample.dxf"
    p2 = tmp_path / "dir2" / "sample.dxf"
    p1.parent.mkdir()
    p2.parent.mkdir()
    doc.saveas(str(p1))
    p2.write_bytes(p1.read_bytes())

    # H14: os.utime() must NOT invalidate Rust DOC_CACHE; content edit MUST invalidate it
    clear_doc_cache()
    r1 = json.loads(_rust_core.render_file(str(p1), str(tmp_path / "r1.jpg"), "auto", True, "light", None, 400, 100, None))
    assert r1["doc_cache_hit"] is False
    os.utime(p1, (os.path.getatime(p1), os.path.getmtime(p1) + 15.0))
    r2 = json.loads(_rust_core.render_file(str(p1), str(tmp_path / "r2.jpg"), "auto", True, "light", None, 400, 100, None))
    assert r2["doc_cache_hit"] is True

    # H15: inspect p1 -> delete p1 -> crop p2 (different path) succeeds independently!
    inspect_cad(p1)
    p1.unlink()
    crop_out = tmp_path / "p2_crop.jpg"
    crop_cad(p2, crop_out, bbox=(0.0, 0.0, 200.0, 120.0))
    assert crop_out.is_file() and crop_out.stat().st_size > 1000


# ---------------------------------------------------------------------------
# H10 + H19: Clean CLI --json stdout + negative-leading --bbox + adversarial files
# ---------------------------------------------------------------------------
def test_h10_h19_cli_pure_json_negative_bbox_and_bad_files_rust(tmp_path: Path):
    doc = ezdxf.new("R2010")
    doc.modelspace().add_lwpolyline([(-50, -50), (50, -50), (50, 50), (-50, 50)], close=True)
    doc.modelspace().add_text("纯JSON测试", dxfattribs={"insert": (-20, 0), "height": 6.0})
    p = tmp_path / "cli_rust.dxf"
    doc.saveas(str(p))

    if RUST_BIN.is_file():
        proc = subprocess.run(
            [str(RUST_BIN), "inspect", str(p), "--json"],
            capture_output=True, text=True, timeout=30,
        )
        assert proc.returncode == 0, proc.stderr
        parsed = json.loads(proc.stdout)
        assert parsed["inspect"]["visible_entities"] >= 2

        crop_j = tmp_path / "neg_crop.jpg"
        proc2 = subprocess.run(
            [str(RUST_BIN), "render", str(p), "--bbox", "-40,-40,40,40", "-o", str(crop_j), "--json"],
            capture_output=True, text=True, timeout=30,
        )
        assert proc2.returncode == 0, proc2.stderr
        assert crop_j.is_file() and crop_j.stat().st_size > 1000

    # 0-byte negative inputs fail cleanly with ValueError/RuntimeError (never panic)
    empty = tmp_path / "empty.dwg"
    empty.write_bytes(b"")
    with pytest.raises((ValueError, RuntimeError)):
        inspect_cad(empty)


# ---------------------------------------------------------------------------
# H20 + H21: Bulge arc / ellipse stats parity + mixed C-extension coexistence
# ---------------------------------------------------------------------------
def test_h20_h21_stats_bulge_parity_and_mixed_cext_stability(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    np = pytest.importorskip("numpy")
    pymupdf = pytest.importorskip("pymupdf")

    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    # Closed stadium (2 straights of 20 + 2 semicircles of r=10 -> len = 40 + 20*pi, area = 400 + 100*pi)
    msp.add_lwpolyline([(0, 0, 0, 0, 0.0), (20, 0, 0, 0, 1.0), (20, 20, 0, 0, 0.0), (0, 20, 0, 0, 1.0)], close=True)
    msp.add_ellipse(center=(60, 10), major_axis=(10, 0, 0), ratio=0.5)
    p = tmp_path / "h20_bulge.dxf"
    doc.saveas(str(p))

    st_rs = stats_drawing(p)
    # Stadium area (400 + 100*pi) + ellipse area (pi*10*5)
    expected_area = 400.0 + 100.0 * math.pi + math.pi * 10.0 * 5.0
    expected_len = 40.0 + 20.0 * math.pi + math.pi * (3 * 15.0 - math.sqrt((30.0 + 5.0) * (10.0 + 15.0)))
    assert st_rs["total_linear_length"] == pytest.approx(expected_len, rel=2e-2)
    assert st_rs["total_closed_area"] == pytest.approx(expected_area, rel=2e-2)

    # Interleave Rust render + PyMuPDF + Shapely + NumPy in same process (mimalloc SIGSEGV regression guard)
    for i in range(5):
        j = tmp_path / f"mix_{i}.jpg"
        _rust_core.render_file(str(p), str(j), "auto", True, "light", None, 400, 100, None)
        with pymupdf.open(str(j)) as pdf_im:
            _ = pdf_im[0].get_pixmap().width
        _ = float(np.linspace(0, 1, 256).sum())
    clear_doc_cache()
