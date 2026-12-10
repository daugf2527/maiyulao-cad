# -*- coding: utf-8 -*-
"""End-to-end tests using synthetically compiled REAL binary .dwg files (via ODAFileConverter).

Generates DXF drawings with exact ground-truth geometry/text/audit/diff answers, compiles them
into genuine binary DWG files across AC1015/AC1021/AC1027/AC1032 via ODAFileConverter, and
verifies the full binary DWG -> ODA -> DXF -> SQLite R*Tree -> cadpeek pipeline.
"""

from __future__ import annotations

import json
import math
import os
import shutil
import subprocess
import tempfile
from pathlib import Path

import pytest

ezdxf = pytest.importorskip("ezdxf")
pytest.importorskip("PIL")
from PIL import Image

from cadpeek import (
    annotate_drawing,
    audit_drawing,
    clear_doc_cache,
    crop_cad,
    diff_drawings,
    export_pdf,
    inspect_cad,
    probe_drawing,
    query_entities,
    stats_drawing,
)


def _find_oda_binary() -> Path | None:
    hit = shutil.which("ODAFileConverter")
    if hit:
        return Path(hit)
    for cand in (
        Path.home() / ".local" / "opt" / "ODAFileConverter-27.1" / "usr" / "bin" / "ODAFileConverter_27.1.0.0" / "ODAFileConverter",
        Path("/usr/bin/ODAFileConverter_27.1.0.0/ODAFileConverter"),
        Path("/usr/bin/ODAFileConverter"),
        Path("/usr/local/bin/ODAFileConverter"),
        Path("/opt/ODAFileConverter/ODAFileConverter"),
    ):
        if cand.is_file():
            return cand
    return None


_ODA_BIN = _find_oda_binary()
_XVFB = shutil.which("xvfb-run")
pytestmark = pytest.mark.skipif(
    not (_ODA_BIN and _XVFB),
    reason="ODAFileConverter + xvfb-run required to compile synthetic binary .dwg files",
)

_ODA_VERSION_MAGIC = {
    "ACAD2000": b"AC1015",
    "ACAD2007": b"AC1021",
    "ACAD2013": b"AC1027",
    "ACAD2018": b"AC1032",
}


def compile_dxf_to_binary_dwg(dxf_path: Path, out_dwg: Path, oda_version: str = "ACAD2018") -> Path:
    """Compile a synthetic .dxf into a real binary .dwg using local ODAFileConverter."""
    if _ODA_BIN is None or _XVFB is None:
        pytest.skip("ODAFileConverter + xvfb-run required to compile synthetic binary .dwg files")
    with tempfile.TemporaryDirectory(prefix="cadpeek_synth_dwg_") as td:
        in_dir = Path(td) / "in"
        out_dir = Path(td) / "out"
        in_dir.mkdir()
        out_dir.mkdir()
        shutil.copy2(dxf_path, in_dir / "src.dxf")

        env = os.environ.copy()
        env["LD_LIBRARY_PATH"] = f"{_ODA_BIN.parent}:{env.get('LD_LIBRARY_PATH', '')}"
        env.pop("WAYLAND_DISPLAY", None)
        cmd = [
            _XVFB, "-a",
            str(_ODA_BIN),
            str(in_dir), str(out_dir),
            oda_version, "DWG", "0", "1", "*.dxf",
        ]
        res = subprocess.run(cmd, env=env, capture_output=True, text=True, timeout=120)
        produced = out_dir / "src.dwg"
        if res.returncode != 0 or not produced.is_file():
            raise RuntimeError(f"ODA DXF->DWG ({oda_version}) failed: {res.stderr or res.stdout}")
        out_dwg.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(produced, out_dwg)

    expected_magic = _ODA_VERSION_MAGIC.get(oda_version)
    if expected_magic is not None:
        assert out_dwg.read_bytes()[:6] == expected_magic
    return out_dwg


# ---------------------------------------------------------------------------
# 1. Multi-version binary DWG ground-truth roundtrip (AC1015 / AC1021 / AC1027 / AC1032)
# ---------------------------------------------------------------------------
@pytest.mark.parametrize(
    "oda_ver,expected_code",
    [
        ("ACAD2000", "AC1015"),
        ("ACAD2007", "AC1021"),
        ("ACAD2013", "AC1027"),
        ("ACAD2018", "AC1032"),
    ],
)
def test_synthetic_binary_dwg_multiversion_ground_truth(tmp_path: Path, oda_ver: str, expected_code: str):
    doc = ezdxf.new("R2010")
    doc.layers.add("WALL", color=3)
    doc.layers.add("REBAR", color=1)
    doc.layers.add("ANNO", color=7)
    msp = doc.modelspace()

    # Exact 100 x 50 closed wall rectangle -> perimeter 300.0, area 5000.0
    msp.add_lwpolyline([(0, 0), (100, 0), (100, 50), (0, 50)], close=True, dxfattribs={"layer": "WALL"})
    # 4 identical anchor bolt circles (radius 5.0 -> total area = 4 * pi * 25 = 314.159)
    for cx, cy in [(20, 15), (80, 15), (20, 35), (80, 35)]:
        msp.add_circle((cx, cy), radius=5.0, dxfattribs={"layer": "REBAR"})

    # Ground-truth block inserted 3 times
    blk = doc.blocks.new("VALVE_SYM")
    blk.add_circle((0, 0), radius=3.0)
    for x in (15, 50, 85):
        msp.add_blockref("VALVE_SYM", (x, 25), dxfattribs={"layer": "ANNO"})

    # Ground-truth Chinese + CAD symbol text
    msp.add_text("主厂房岩锚梁 %%c25@200", dxfattribs={"height": 3.5, "insert": (10, 60), "layer": "ANNO"})
    msp.add_mtext("混凝土强度等级 C35\\P保护层厚度 50mm", dxfattribs={"char_height": 3.0, "insert": (10, 75), "layer": "ANNO"})

    src_dxf = tmp_path / f"gt_{oda_ver}.dxf"
    doc.saveas(str(src_dxf))
    bin_dwg = compile_dxf_to_binary_dwg(src_dxf, tmp_path / f"gt_{oda_ver}.dwg", oda_version=oda_ver)

    # Probe real binary DWG header via pure-Rust probe
    probe = probe_drawing(bin_dwg)
    assert probe["version_code"] == expected_code

    clear_doc_cache()
    info = inspect_cad(bin_dwg)
    assert info["active_layout"] == "Model"
    assert len(info["texts"]) >= 2

    prev_jpg = tmp_path / f"prev_{oda_ver}.jpg"
    crop_cad(bin_dwg, prev_jpg)
    assert prev_jpg.is_file() and prev_jpg.stat().st_size > 500

    # Search decoded Chinese + rebar Ø symbol
    q_res = query_entities(bin_dwg, types=["TEXT", "MTEXT"])
    txt_vals = [e.get("text") or "" for e in q_res.get("entities", [])]
    matched = [t for t in txt_vals if "岩锚梁" in t]
    assert len(matched) >= 1
    assert "Ø25@200" in matched[0] or "Φ25@200" in matched[0]

    # Exact geometry & block counts from binary DWG
    st = stats_drawing(bin_dwg)
    blocks_by_name = {b["block"]: b["count"] for b in st["by_block"]}
    assert blocks_by_name.get("VALVE_SYM") == 3
    layers_by_name = {ly["layer"]: ly for ly in st["by_layer"]}
    assert layers_by_name["WALL"]["total_length"] == pytest.approx(300.0, rel=1e-2)
    assert layers_by_name["WALL"]["closed_area"] == pytest.approx(5000.0, rel=1e-2)
    assert layers_by_name["REBAR"]["closed_area"] == pytest.approx(4 * math.pi * 25.0, rel=1e-2)


# ---------------------------------------------------------------------------
# 2. Synthetic binary DWG audit: positive valid vs negative tampered/mismatched/unclosed
# ---------------------------------------------------------------------------
def test_synthetic_binary_dwg_audit_positive_and_negative(tmp_path: Path):
    doc = ezdxf.new("R2010")
    doc.layers.add("EXCAV", color=3)
    doc.layers.add("OPEN_GAP", color=4)
    doc.layers.add("DIM", color=2)
    doc.layers.add("ANNO", color=7)
    msp = doc.modelspace()

    # Positive linear dimension: 100.0 span, authentic "<>" (NOT an anomaly)
    d_ok = msp.add_linear_dim(base=(0, -15), p1=(0, 0), p2=(100, 0), dxfattribs={"layer": "DIM"})
    d_ok.render()

    # Negative tampered linear dimension: 100.0 span forcibly overridden to "150" (+50% critical anomaly!)
    d_bad = msp.add_linear_dim(base=(0, -35), p1=(0, 0), p2=(100, 0), text="150", dxfattribs={"layer": "DIM"})
    d_bad.render()

    # Positive closed excavation section: 10 x 5 = 50.0 m²
    msp.add_lwpolyline([(0, 0), (10, 0), (10, 5), (0, 5)], close=True, dxfattribs={"layer": "EXCAV"})
    msp.add_text("A=50.0m²", dxfattribs={"height": 1.2, "insert": (2, 2), "layer": "ANNO"})

    # Negative mismatched area label inside another polygon: 10 x 4 = 40.0 m² but text claims 85.0 m²!
    msp.add_lwpolyline([(30, 0), (40, 0), (40, 4), (30, 4)], close=True, dxfattribs={"layer": "EXCAV"})
    msp.add_text("面积=85.0㎡", dxfattribs={"height": 1.2, "insert": (31, 1.5), "layer": "ANNO"})

    # Positive small-gap stitched loop (0.2 gap < gap_tol=0.5 -> stitched into 20x10=200 loop)
    msp.add_line((60, 0), (80, 0), dxfattribs={"layer": "OPEN_GAP"})
    msp.add_line((80, 0.2), (80, 10), dxfattribs={"layer": "OPEN_GAP"})
    msp.add_line((80, 10), (60, 10), dxfattribs={"layer": "OPEN_GAP"})
    msp.add_line((60, 10), (60, 0), dxfattribs={"layer": "OPEN_GAP"})

    # Negative wide-gap open U-shape (5.0 gap >> gap_tol=0.5 -> must NOT close)
    msp.add_line((100, 0), (120, 0), dxfattribs={"layer": "OPEN_GAP"})
    msp.add_line((120, 0), (120, 10), dxfattribs={"layer": "OPEN_GAP"})
    msp.add_line((120, 10), (105, 10), dxfattribs={"layer": "OPEN_GAP"})  # 5.0 gap on left

    # Positive LEADER pointing to target circle at (150, 20)
    msp.add_circle((150, 20), radius=4.0, dxfattribs={"layer": "EXCAV"})
    msp.add_leader([(150, 20), (165, 35), (175, 35)], dxfattribs={"layer": "ANNO"})
    msp.add_text("1#排水泵房", dxfattribs={"height": 2.5, "insert": (176, 34), "layer": "ANNO"})

    src_dxf = tmp_path / "audit_gt.dxf"
    doc.saveas(str(src_dxf))
    bin_dwg = compile_dxf_to_binary_dwg(src_dxf, tmp_path / "audit_gt.dwg", oda_version="ACAD2018")

    res = audit_drawing(bin_dwg, gap_tol=0.5)

    # 1. Dimension audit: exact 1 high-severity tamper ("150"), valid "100" NOT flagged
    dim_anoms = res["dim_anomalies"]
    assert len(dim_anoms) == 1
    assert dim_anoms[0]["severity"] == "high"
    assert "150" in str(dim_anoms[0]["shown"])

    # 2. Closed loop area cross-check: 50.0 m² matches, 85.0 m² mismatches!
    checks = res["area_checks"]
    by_claim = {round(c["claimed_m2"], 1): c for c in checks}
    assert 50.0 in by_claim and by_claim[50.0]["status"] == "match"
    assert 85.0 in by_claim and by_claim[85.0]["status"] == "mismatch"

    # 3. Stitched small-gap loop (area ~200) is closed; wide-gap U-shape is NOT falsely closed
    non_circle_areas = sorted(
        lp["area_cad"] for lp in res["top_loops"] if lp.get("source") != "circle"
    )
    assert any(abs(a - 200.0) < 5.0 for a in non_circle_areas)
    assert len(non_circle_areas) == 3  # 50, 40, and stitched 200 (NOT the wide-gap U-shape)
    assert res["stitched_open_cycles"] == 1

    # 4. Semantic graph binds leader "1#排水泵房" to the circle
    bindings = res["leader_bindings"]
    assert any("1#排水泵房" in (b.get("text") or "") for b in bindings)


# ---------------------------------------------------------------------------
# 3. Synthetic binary DWG diff (v1.dwg vs v2.dwg) + redline DXF/PDF/JPG + self-diff zero noise
# ---------------------------------------------------------------------------
def test_synthetic_binary_dwg_diff_and_self_diff(tmp_path: Path):
    pytest.importorskip("pymupdf")
    def _build(revised: bool) -> Path:
        doc = ezdxf.new("R2010")
        msp = doc.modelspace()
        msp.add_lwpolyline([(0, 0), (200, 0), (200, 120), (0, 120)], close=True)
        msp.add_line((0, 60), (200, 60))
        if not revised:
            msp.add_line((20, 20), (80, 20))  # will be removed in v2
            msp.add_text("衬砌等级 C30", dxfattribs={"height": 6.0, "insert": (30, 80)})
        else:
            msp.add_circle((140, 40), radius=15.0)  # added in v2
            msp.add_text("衬砌等级 C35", dxfattribs={"height": 6.0, "insert": (30, 80)})  # modified
        dxf_p = tmp_path / ("rev2.dxf" if revised else "rev1.dxf")
        doc.saveas(str(dxf_p))
        return compile_dxf_to_binary_dwg(dxf_p, tmp_path / ("rev2.dwg" if revised else "rev1.dwg"))

    v1_dwg = _build(revised=False)
    v2_dwg = _build(revised=True)
    cdir = tmp_path / "cache"

    # Negative control (identical binary DWG self-diff): MUST report 0 changes
    self_res = diff_drawings(v1_dwg, v1_dwg)
    assert self_res["added"] == 0
    assert self_res["removed"] == 0
    assert self_res["modified"] == 0

    # Positive diff (real revision): catches removed line, added circle, modified text + exports PDF/JPG + annotate DXF
    out_dxf = tmp_path / "bin_redline.dxf"
    out_pdf = tmp_path / "bin_redline.pdf"
    out_jpg = tmp_path / "bin_redline.jpg"
    res = diff_drawings(v1_dwg, v2_dwg, redline_pdf=str(out_pdf), redline_jpg=str(out_jpg))
    assert res["added"] >= 1
    assert res["removed"] >= 1
    assert any("C30" in c.get("detail", "") and "C35" in c.get("detail", "") for c in res["changes"])
    assert out_pdf.is_file() and out_jpg.is_file()
    annotate_drawing(v2_dwg, out_dxf, notes=[{"x": 140.0, "y": 40.0, "message": "CHK"}], layer_name="DIFF_REVCLOUD")
    assert out_dxf.is_file()
    reloaded = ezdxf.readfile(str(out_dxf))
    assert any(e.dxf.layer == "DIFF_REVCLOUD" for e in reloaded.modelspace())


# ---------------------------------------------------------------------------
# 4. Synthetic binary DWG XClip + Light & Dark theme rendering + PDF + Crop
# ---------------------------------------------------------------------------
def test_synthetic_binary_dwg_xclip_light_dark_crop_pdf(tmp_path: Path):
    from ezdxf.xclip import XClip

    doc = ezdxf.new("R2010")
    blk = doc.blocks.new("HUGE_SITE")
    blk.add_lwpolyline([(0, 0), (10000, 0), (10000, 10000), (0, 10000)], close=True, dxfattribs={"color": 5})
    blk.add_line((20, 20), (180, 80), dxfattribs={"color": 2})  # yellow line visible inside clip

    msp = doc.modelspace()
    ins = msp.add_blockref("HUGE_SITE", insert=(0, 0))
    XClip(ins).set_wcs_clipping_path([(0, 0), (200, 0), (200, 100), (0, 100)])
    msp.add_text("XCLIP_OK", dxfattribs={"height": 8.0, "insert": (40, 45), "color": 5})

    src_dxf = tmp_path / "xclip_gt.dxf"
    doc.saveas(str(src_dxf))
    bin_dwg = compile_dxf_to_binary_dwg(src_dxf, tmp_path / "xclip_gt.dwg", oda_version="ACAD2018")

    light_jpg = tmp_path / "light.jpg"
    dark_jpg = tmp_path / "dark.jpg"
    crop_jpg = tmp_path / "crop.jpg"
    out_pdf = tmp_path / "out.pdf"

    info = inspect_cad(bin_dwg)
    # BBox must be clipped to ~200x100, NOT blown up to 10000x10000!
    bb = info["bbox"]
    assert bb is not None and bb["width"] < 300.0 and bb["height"] < 200.0

    crop_cad(bin_dwg, light_jpg, theme="color")
    crop_cad(bin_dwg, dark_jpg, theme="dark")
    crop_cad(bin_dwg, crop_jpg, bbox=(20.0, 10.0, 180.0, 90.0))
    export_pdf(bin_dwg, out_pdf, theme="color")

    assert light_jpg.is_file() and dark_jpg.is_file() and crop_jpg.is_file() and out_pdf.is_file()
    with Image.open(light_jpg) as im_l, Image.open(dark_jpg) as im_d:
        # Light paper corner is white; dark paper corner is black
        assert min(im_l.convert("RGB").getpixel((2, 2))) > 220
        assert max(im_d.convert("RGB").getpixel((2, 2))) < 40
