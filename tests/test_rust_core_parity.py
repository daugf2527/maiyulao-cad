# -*- coding: utf-8 -*-
"""Zero-ODA accuracy & rendering verification tests for native Rust core (`cadpeek._rust_core`)."""

from __future__ import annotations

import json
import math
import shutil
import subprocess
from pathlib import Path

import pytest

ezdxf = pytest.importorskip("ezdxf")

from cadpeek import (
    _rust_core,
    clear_doc_cache,
    crop_cad,
    inspect_cad,
    query_entities,
    stats_drawing,
    version,
)
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
from test_synthetic_binary_dwg import compile_dxf_to_binary_dwg

ROOT = Path(__file__).resolve().parents[1]
RUST_BIN = Path(
    shutil.which("maiyulao-cad")
    or str(ROOT / "rust" / "cadpeek_rs" / "target" / "release" / "maiyulao-cad")
)


def _build_ground_truth_dxf(path: Path) -> Path:
    doc = ezdxf.new("R2010")
    doc.layers.add("WALL", color=3)
    doc.layers.add("HOLE", color=1)
    doc.layers.add("FROZEN_LY", color=4)
    doc.layers.get("FROZEN_LY").freeze()
    msp = doc.modelspace()

    msp.add_lwpolyline([(0, 0), (80, 0), (80, 40), (0, 40)], close=True, dxfattribs={"layer": "WALL"})
    msp.add_circle((20, 20), radius=10.0, dxfattribs={"layer": "HOLE"})
    msp.add_circle((60, 20), radius=10.0, dxfattribs={"layer": "HOLE"})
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
    ver = version()
    assert ver is not None and "acadrust" in ver
    if RUST_BIN.is_file():
        res = subprocess.run([str(RUST_BIN), "doctor", "--json"], capture_output=True, text=True, check=True)
        doc_info = json.loads(res.stdout)
        assert doc_info["ok"] is True


def test_rust_analytical_truth_on_binary_dwg_with_zero_oda(tmp_path: Path):
    dxf_p = _build_ground_truth_dxf(tmp_path / "parity.dxf")
    bin_dwg = compile_dxf_to_binary_dwg(dxf_p, tmp_path / "parity.dwg", oda_version="ACAD2018")

    ins_rs = inspect_cad(bin_dwg)
    st_rs = stats_drawing(bin_dwg)
    q_rs = query_entities(bin_dwg, types=["TEXT", "MTEXT"])

    assert ins_rs["active_layout"] == "Model"
    assert ins_rs["visible_entities"] == 7
    assert len(ins_rs["texts"]) == 2
    hits = [e.get("text", "") for e in q_rs["entities"] if "水泵" in (e.get("text") or "")]
    assert len(hits) == 1 and ("Ø25" in hits[0] or "Φ25" in hits[0])

    assert st_rs["total_visible_entities"] == 7
    assert st_rs["total_inserts"] == 2
    by_layer = {r["layer"]: r for r in st_rs["by_layer"]}
    # v11 D2: Even-Odd net area subtracts 2 HOLE (r=10) + 2 PUMP_UNIT (r=2) circles from WALL 80x40;
    # NonZero gross area remains 3200.0; per-layer HOLE = 200*pi
    assert st_rs["total_closed_area"] == pytest.approx(3200.0 - 208.0 * math.pi, rel=1e-2)
    assert st_rs["total_gross_area"] == pytest.approx(3200.0, rel=1e-2)
    assert by_layer["HOLE"]["closed_area"] == pytest.approx(2 * math.pi * 100.0, rel=1e-2)
    # Two PUMP_UNIT inserts expand r=2.0 circles (+ 8*pi perimeter)
    assert st_rs["total_linear_length"] == pytest.approx(240.0 + 2 * 2 * math.pi * 10.0 + 2 * 2 * math.pi * 2.0, rel=1e-2)

    st_wall = stats_drawing(bin_dwg, layer_filter="WALL")
    assert [r["layer"] for r in st_wall["by_layer"]] == ["WALL"]
    assert st_wall["by_layer"][0]["closed_area"] == pytest.approx(3200.0, rel=1e-2)


def test_rust_core_clean_error_on_corrupted_dwg(tmp_path: Path):
    bad_dwg = tmp_path / "bad.dwg"
    bad_dwg.write_bytes(b"AC1032" + b"\xff\x00\xde\xad" * 64)
    with pytest.raises(RuntimeError):
        stats_drawing(bad_dwg)


def test_rust_renderer_zero_oda_light_dark_crop_and_grid(tmp_path: Path):
    pytest.importorskip("PIL")
    from PIL import Image
    from test_synthetic_binary_dwg import _ODA_BIN, _XVFB, compile_dxf_to_binary_dwg

    static_dwg = Path(__file__).resolve().parent / "fixtures" / "synthetic_parity_ac1032.dwg"
    if _ODA_BIN is not None and _XVFB is not None:
        dxf_p = _build_ground_truth_dxf(tmp_path / "render_parity.dxf")
        bin_dwg = compile_dxf_to_binary_dwg(dxf_p, tmp_path / "render_parity.dwg", oda_version="ACAD2018")
    elif static_dwg.is_file():
        bin_dwg = static_dwg
    else:
        pytest.skip("Neither ODAFileConverter nor prebuilt synthetic_parity_ac1032.dwg available")
    clear_doc_cache()

    light_jpg = tmp_path / "light.jpg"
    crop_cad(bin_dwg, light_jpg, theme="color", coord_grid=True)
    assert light_jpg.is_file() and light_jpg.stat().st_size > 2000

    dark_jpg = tmp_path / "dark.jpg"
    crop_cad(bin_dwg, dark_jpg, theme="dark")
    assert dark_jpg.is_file() and dark_jpg.stat().st_size > 1500
    with Image.open(dark_jpg) as im_d:
        rgb_d = im_d.convert("RGB")
        assert max(rgb_d.getpixel((2, 2))) < 35
        bright_px = sum(1 for px in rgb_d.get_flattened_data() if max(px) > 100)
        assert bright_px > 100

    crop_jpg = tmp_path / "crop.jpg"
    crop_cad(bin_dwg, crop_jpg, bbox=(0.0, 0.0, 80.0, 40.0), coord_grid=True)
    assert crop_jpg.is_file() and crop_jpg.stat().st_size > 1500
    clear_doc_cache()


def test_rust_renderer_paperspace_viewport_and_ctb(tmp_path: Path):
    doc = ezdxf.new("R2010")
    doc.modelspace().add_circle((50, 50), radius=30)
    psp = doc.layout("Layout1")
    psp.add_viewport(center=(100, 100), size=(150, 100), view_center_point=(50, 50), view_height=80)
    psp.add_line((0, 0), (200, 0))
    ps_dxf = tmp_path / "ps_vp.dxf"
    doc.saveas(str(ps_dxf))

    out_vp = tmp_path / "vp.jpg"
    res_vp = crop_cad(ps_dxf, out_vp, layout="Layout1")
    assert res_vp.get("ok") is True and out_vp.is_file() and out_vp.stat().st_size > 500


def test_rust_renderer_dashed_center_phantom_bylayer_linetypes(tmp_path: Path):
    pytest.importorskip("PIL")
    from PIL import Image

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
                # White background is (255,255,255); any colored/dark ink drops at least one RGB channel < 210
                ink = any(min(rgb.getpixel((px, max(0, min(H - 1, py + dy))))) < 210 for dy in (-2, -1, 0, 1, 2))
                if ink != prev:
                    trans += 1
                    prev = ink
            counts[name] = trans
    assert counts["cont"] <= 4
    assert counts["dash"] >= 16
    assert counts["center"] >= 20
    assert counts["bylayer"] >= 16
