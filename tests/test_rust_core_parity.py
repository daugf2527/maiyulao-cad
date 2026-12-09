# -*- coding: utf-8 -*-
"""Parity & zero-ODA verification tests for native Rust core (`cadpeek._rust_core`)."""

from __future__ import annotations

import math
from pathlib import Path
from unittest import mock

import pytest

ezdxf = pytest.importorskip("ezdxf")

from cadpeek import (
    doctor,
    inspect_cad,
    rust_core_available,
    rust_core_version,
    search_cad,
    stats_drawing,
)
import sys
sys.path.insert(0, str(Path(__file__).resolve().parent))
from test_synthetic_binary_dwg import compile_dxf_to_binary_dwg


def _build_ground_truth_dxf(path: Path) -> Path:
    doc = ezdxf.new("R2010")
    doc.layers.add("WALL", color=3)
    doc.layers.add("HOLE", color=1)
    doc.layers.add("FROZEN_LY", color=4)
    doc.layers.get("FROZEN_LY").freeze()
    msp = doc.modelspace()

    # Exact 80 x 40 rectangle -> length 240.0, area 3200.0
    msp.add_lwpolyline([(0, 0), (80, 0), (80, 40), (0, 40)], close=True, dxfattribs={"layer": "WALL"})
    # 2 circles radius 10.0 -> length 40*pi, area 200*pi
    msp.add_circle((20, 20), radius=10.0, dxfattribs={"layer": "HOLE"})
    msp.add_circle((60, 20), radius=10.0, dxfattribs={"layer": "HOLE"})
    # Frozen entity (must be excluded by both engines!)
    msp.add_line((0, 0), (500, 500), dxfattribs={"layer": "FROZEN_LY"})

    blk = doc.blocks.new("PUMP_UNIT")
    blk.add_circle((0, 0), radius=2.0)
    msp.add_blockref("PUMP_UNIT", (40, 20), dxfattribs={"layer": "WALL"})
    msp.add_blockref("PUMP_UNIT", (40, 30), dxfattribs={"layer": "WALL"})

    msp.add_text("主厂房水泵 %%c25", dxfattribs={"height": 3.0, "insert": (5, 50), "layer": "WALL"})
    msp.add_mtext("混凝土 C35\\P抗渗 W8", dxfattribs={"char_height": 3.0, "insert": (5, 65), "layer": "WALL"})
    doc.saveas(str(path))
    return path


def test_rust_core_loaded_and_reported_by_doctor():
    assert rust_core_available() is True
    ver = rust_core_version()
    assert ver is not None and "acadrust" in ver
    doc_info = doctor()
    assert doc_info["ok"] is True
    assert doc_info["rust_core"] == ver


def test_rust_vs_ezdxf_exact_parity_on_binary_dwg_with_zero_oda(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    pytest.importorskip("shapely")
    dxf_p = _build_ground_truth_dxf(tmp_path / "parity.dxf")
    bin_dwg = compile_dxf_to_binary_dwg(dxf_p, tmp_path / "parity.dwg", oda_version="ACAD2018")

    # 1. Run ezdxf baseline
    monkeypatch.setenv("CADPEEK_ENGINE", "ezdxf")
    ins_py = inspect_cad(bin_dwg, no_preview=True, use_cache=False, cache_dir=tmp_path / "c_py")
    st_py = stats_drawing(bin_dwg, cache_dir=tmp_path / "c_py")

    # 2. Run Rust core with ensure_dxf FORBIDDEN -> proves 100% zero-ODA execution!
    monkeypatch.setenv("CADPEEK_ENGINE", "rust")
    with mock.patch("cadpeek.core.ensure_dxf", side_effect=AssertionError("ODA must NOT be invoked on Rust fast path")):
        ins_rs = inspect_cad(bin_dwg, no_preview=True, use_cache=False, cache_dir=tmp_path / "c_rs")
        st_rs = stats_drawing(bin_dwg, csv_dir=tmp_path / "csv_rs", cache_dir=tmp_path / "c_rs")
        srch_rs = search_cad(bin_dwg, "水泵", cache_dir=tmp_path / "c_rs")

    assert ins_rs.get("engine") == "rust"
    assert st_rs.get("engine") == "rust"
    assert ins_rs["active_layout"] == ins_py["active_layout"] == "Model"
    assert ins_rs["geometry"]["visible_entities"] == ins_py["geometry"]["visible_entities"] == 7
    assert ins_rs["text_count"] == ins_py["text_count"] == 2
    assert len(srch_rs["text_hits"]) == 1
    assert "Ø25" in srch_rs["text_hits"][0]["text"] or "Φ25" in srch_rs["text_hits"][0]["text"]

    # Exact stats parity (blocks, total length, total closed area, CSV)
    assert st_rs["summary"]["total_visible_entities"] == st_py["summary"]["total_visible_entities"] == 7
    assert st_rs["summary"]["total_inserts"] == st_py["summary"]["total_inserts"] == 2
    assert st_rs["summary"]["total_linear_length"] == pytest.approx(st_py["summary"]["total_linear_length"], rel=1e-2)
    assert st_rs["summary"]["total_closed_area"] == pytest.approx(st_py["summary"]["total_closed_area"], rel=1e-2)
    assert st_rs["summary"]["total_closed_area"] == pytest.approx(3200.0 + 2 * math.pi * 100.0, rel=1e-2)
    assert Path(st_rs["csv_files"]["blocks_csv"]).is_file()
    assert Path(st_rs["csv_files"]["layers_csv"]).is_file()

    # layer_filter parity
    st_wall = stats_drawing(bin_dwg, layer_filter="WALL")
    assert [r["layer"] for r in st_wall["by_layer"]] == ["WALL"]
    assert st_wall["by_layer"][0]["closed_area"] == pytest.approx(3200.0, rel=1e-2)


def test_rust_core_auto_fallback_on_corrupted_dwg(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    monkeypatch.setenv("CADPEEK_ENGINE", "auto")
    bad_dwg = tmp_path / "bad.dwg"
    bad_dwg.write_bytes(b"AC1032" + b"\xff\x00\xde\xad" * 64)
    # Must fall back cleanly (and fail cleanly via ODA RuntimeError, never Rust panic)
    with pytest.raises(RuntimeError):
        stats_drawing(bad_dwg, cache_dir=tmp_path / "c_bad")


def test_rust_renderer_zero_oda_light_dark_crop_and_grid(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    pytest.importorskip("PIL")
    from PIL import Image
    from cadpeek import clear_doc_cache, crop_cad

    dxf_p = _build_ground_truth_dxf(tmp_path / "render_parity.dxf")
    bin_dwg = compile_dxf_to_binary_dwg(dxf_p, tmp_path / "render_parity.dwg", oda_version="ACAD2018")
    cdir = tmp_path / "c_render"
    clear_doc_cache()

    # Pure Rust inspect + preview + dark + crop + grid with ODA strictly forbidden!
    monkeypatch.setenv("CADPEEK_ENGINE", "rust")
    with mock.patch("cadpeek.core.ensure_dxf", side_effect=AssertionError("ODA must NOT be called")):
        light_jpg = tmp_path / "light.jpg"
        res_l = inspect_cad(bin_dwg, preview=light_jpg, theme="color", engine="rust", grid=True, cache_dir=cdir)
        assert res_l.get("engine") == "rust"
        assert light_jpg.is_file() and light_jpg.stat().st_size > 2000

        dark_jpg = tmp_path / "dark.jpg"
        res_d = inspect_cad(bin_dwg, preview=dark_jpg, theme="dark", engine="rust", cache_dir=cdir)
        assert dark_jpg.is_file() and dark_jpg.stat().st_size > 1500
        with Image.open(dark_jpg) as im_d:
            rgb_d = im_d.convert("RGB")
            assert max(rgb_d.getpixel((2, 2))) < 35
            bright_px = sum(1 for px in rgb_d.get_flattened_data() if max(px) > 100)
            assert bright_px > 100

        crop_jpg = tmp_path / "crop.jpg"
        crop_out = crop_cad(bin_dwg, bbox=(0, 0, 80, 40), out=crop_jpg, engine="rust", grid=True, cache_dir=cdir)
        assert crop_out == crop_jpg and crop_jpg.stat().st_size > 1500

    clear_doc_cache()


def test_rust_renderer_safe_auto_fallback_on_paperspace_viewport_and_killswitch(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
):
    from cadpeek.rust_bridge import try_rust_render

    # 1. Synthetic DXF with PaperSpace VIEWPORT -> native Rust v8.0.0 renders VIEWPORTs directly
    doc = ezdxf.new("R2010")
    doc.modelspace().add_circle((50, 50), radius=30)
    psp = doc.layout("Layout1")
    psp.add_viewport(center=(100, 100), size=(150, 100), view_center_point=(50, 50), view_height=80)
    psp.add_line((0, 0), (200, 0))
    ps_dxf = tmp_path / "ps_vp.dxf"
    doc.saveas(str(ps_dxf))

    out_vp = tmp_path / "vp.jpg"
    res_auto = try_rust_render(ps_dxf, out_vp, layout="Layout1", engine="auto")
    assert res_auto is not None and res_auto.get("ok") is True
    assert res_auto.get("engine") == "rust"
    assert out_vp.is_file() and out_vp.stat().st_size > 500

    # 2. Global kill-switch CADPEEK_RENDER_ENGINE=pymupdf disables Rust render in auto mode
    dxf_ok = _build_ground_truth_dxf(tmp_path / "killswitch.dxf")
    monkeypatch.setenv("CADPEEK_RENDER_ENGINE", "pymupdf")
    assert try_rust_render(dxf_ok, tmp_path / "ks.jpg", engine="auto") is None

    # 3. CTB plot style now succeeds natively via Rust in auto mode
    monkeypatch.setenv("CADPEEK_RENDER_ENGINE", "auto")
    ctb_jpg = tmp_path / "ctb.jpg"
    res_ctb = try_rust_render(dxf_ok, ctb_jpg, ctb="monochrome.ctb", engine="auto")
    assert res_ctb is not None and res_ctb.get("ok") is True
    assert res_ctb.get("engine") == "rust"
    assert ctb_jpg.is_file() and ctb_jpg.stat().st_size > 500


def test_rust_renderer_dashed_center_phantom_bylayer_linetypes(tmp_path: Path):
    pytest.importorskip("PIL")
    from PIL import Image
    from cadpeek import _rust_core

    doc = ezdxf.new("R2010")
    doc.linetypes.add("DASHED", pattern=[12.0, 8.0, -4.0])
    doc.linetypes.add("CENTER", pattern=[20.0, 12.0, -3.0, 2.0, -3.0])
    doc.layers.add("HIDDEN_WALL", color=5, linetype="DASHED")
    msp = doc.modelspace()
    msp.add_line((10, 20), (190, 20), dxfattribs={"linetype": "Continuous", "color": 7})
    msp.add_line((10, 50), (190, 50), dxfattribs={"linetype": "DASHED", "color": 1})
    msp.add_line((10, 80), (190, 80), dxfattribs={"linetype": "CENTER", "color": 6})
    msp.add_line((10, 110), (190, 110), dxfattribs={"linetype": "ByLayer", "layer": "HIDDEN_WALL", "color": 256})
    p = tmp_path / "lt.dxf"
    doc.saveas(str(p))

    out = tmp_path / "lt.jpg"
    _rust_core.render_file(str(p), str(out), "auto", True, "light", (0.0, 0.0, 200.0, 130.0), 800, 200, None)
    with Image.open(out) as im:
        rgb = im.convert("RGB")
        W, H = rgb.size
        counts = {}
        for name, y in [("cont", 20.0), ("dash", 50.0), ("center", 80.0), ("bylayer", 110.0)]:
            py = int(round((130.0 - y) / 130.0 * (H - 40) + 20))
            trans, prev = 0, False
            for px in range(int(W * 0.15), int(W * 0.85)):
                ink = any(max(rgb.getpixel((px, max(0, min(H - 1, py + dy))))) < 210 for dy in (-2, -1, 0, 1, 2))
                if ink != prev:
                    trans += 1
                    prev = ink
            counts[name] = trans
    assert counts["cont"] <= 4
    assert counts["dash"] >= 16
    assert counts["center"] >= 20
    assert counts["bylayer"] >= 16
