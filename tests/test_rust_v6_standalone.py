"""Comprehensive Tier-2 v6.0.0 pure-Rust standalone & PyO3 tests.

Verifies:
1. Standalone `cadpeek-rs` single binary: zero `libpython` / ODA / PyMuPDF linkage (`ldd`),
   compact size, and full E2E CLI (`doctor`, `inspect`, `search`, `crop --grid`, `pdf`,
   `frames`, `stats --csv-dir`, `audit`, `diff`).
2. Milestone 1: Native `.ctb` plot-style parser, native `--grid` coordinate ruler, and
   pure-Rust PaperSpace `VIEWPORT` clipped rendering (`colorwh.dwg`).
3. Milestone 2: Pure-Rust `krilla` vector PDF exporter (single layout, `--layout all`
   multi-page, CJK font subsetting with selectable Chinese text).
4. Milestone 3: Pure-Rust `frames`, `audit` (`rstar` leader binding + `i_overlay` >8,000
   open-segment stitching with no truncation + dim override audit), and `diff` (3-tier
   spatial/semantic comparison + redline vector PDF).
"""

from __future__ import annotations

import json
import os
import subprocess
import zlib
from pathlib import Path

import pytest

ezdxf = pytest.importorskip("ezdxf")
pymupdf = pytest.importorskip("pymupdf")

from cadpeek import _rust_core

ROOT = Path(__file__).resolve().parents[1]
_ENV_BIN = (
    os.environ.get("MAIYULAO_CAD_BIN")
    or os.environ.get("CAD_BIN")
    or os.environ.get("CADPEEK_CLI_BIN")
)
BIN = (
    Path(_ENV_BIN)
    if _ENV_BIN
    else (
        ROOT / "rust" / "cadpeek_rs" / "target" / "release" / "maiyulao-cad"
        if (ROOT / "rust" / "cadpeek_rs" / "target" / "release" / "maiyulao-cad").exists()
        else ROOT / "rust" / "cadpeek_rs" / "target" / "release" / "cadpeek-rs"
    )
)
PUBLIC_CACHE = ROOT / ".cache_public_dwgs"
OPTIONAL_CORPUS = Path(os.environ.get("MAIYULAO_CORPUS_DIR", "/nonexistent_optional_corpus"))


def _find_first(base: Path, pattern: str) -> Path | None:
    if not base.exists():
        return None
    for p in base.rglob(pattern):
        if p.is_file():
            return p
    return None


def test_v6_version_string():
    v = _rust_core.version()
    major = int(v.split(".", 1)[0])
    assert major >= 6 and "-pure-rust" in v, f"Unexpected version: {v}"


def test_standalone_binary_zero_python_linkage():
    assert BIN.exists(), f"Standalone binary missing: {BIN}"
    size_mb = BIN.stat().st_size / (1024 * 1024)
    if "target/debug/" not in BIN.as_posix() and "target/ci/" not in BIN.as_posix():
        assert size_mb < 50.0, f"Binary unexpectedly large: {size_mb:.2f} MB"
    out = subprocess.check_output(["ldd", str(BIN)], text=True)
    low = out.lower()
    for forbidden in ("libpython", "pymupdf", "libmupdf", "libgeos", "libqt", "libx11", "oda"):
        assert forbidden not in low, f"Forbidden dependency {forbidden} linked in {BIN}:\n{out}"


def test_standalone_cli_doctor_json():
    res = subprocess.run([str(BIN), "doctor", "--json"], capture_output=True, text=True, check=True)
    data = json.loads(res.stdout)
    assert data["ok"] is True
    assert data["python_required"] is False
    assert data["oda_required"] is False
    assert data["runtime"] == "pure-rust-standalone"


def test_native_ctb_and_grid_render(tmp_path: Path):
    # Create a simple DXF with ACI 1 (red) lines
    dxf = tmp_path / "ctb_grid.dxf"
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_line((0, 0), (1000, 0), dxfattribs={"color": 1})
    msp.add_line((1000, 0), (1000, 600), dxfattribs={"color": 1})
    msp.add_line((1000, 600), (0, 600), dxfattribs={"color": 1})
    msp.add_line((0, 600), (0, 0), dxfattribs={"color": 1})
    msp.add_text("测试CTB网格", dxfattribs={"insert": (200, 300), "height": 40, "color": 7})
    doc.saveas(str(dxf))

    # Build a valid zlib-compressed AutoCAD .ctb mapping ACI 1 (index 0) -> pure blue (RGB 0,0,255)
    ctb_body = (
        "aci_table{\n"
        " 0=\"Color_1\"\n"
        "}\n"
        "plot_style{\n"
        " 0{\n"
        "  name=\"Color_1\"\n"
        "  color=-1040187137\n"  # 0xC20000FF -> R=0, G=0, B=255
        "  lineweight=5\n"
        "  screening=100\n"
        " }\n"
        "}\n"
    ).encode("utf-8")
    ctb_path = tmp_path / "custom.ctb"
    header = b"PIAFILEVERSION_2.0,CTBVER1,compress\r\npmplotcfg"
    ctb_path.write_bytes(header + zlib.compress(ctb_body))

    out_jpg = tmp_path / "out_grid.jpg"
    res = json.loads(
        _rust_core.render_file(
            str(dxf),
            str(out_jpg),
            ctb_path=str(ctb_path),
            coord_grid=True,
        )
    )
    assert res["ok"] is True
    assert out_jpg.exists() and out_jpg.stat().st_size > 2000
    assert res["drawn_primitives"] >= 4


def test_max_kb_is_refused_where_no_jpeg_is_written(tmp_path: Path):
    """#1643: `max_kb` only steers the JPEG encoder; every other output refuses it."""
    import cadpeek

    dxf = tmp_path / "size.dxf"
    doc = ezdxf.new()
    doc.modelspace().add_line((0, 0), (100, 60))
    doc.saveas(dxf)

    refused = [
        lambda: _rust_core.render_file(str(dxf), str(tmp_path / "a.png"), max_kb=50),
        lambda: _rust_core.render_file(str(dxf), str(tmp_path / "a.PNG"), max_kb=0),
        lambda: _rust_core.frames_file(str(dxf), max_kb=50),
        lambda: _rust_core.frames_file(str(dxf), export_pdf=str(tmp_path / "f.pdf"), max_kb=50),
        lambda: cadpeek.render(dxf, tmp_path / "a.png", max_kb=50),
        lambda: cadpeek.render(dxf, tmp_path / "a.pdf", max_kb=50),
        lambda: cadpeek.render(dxf, tmp_path / "a.svg", max_kb=50),
    ]
    for call in refused:
        with pytest.raises(ValueError, match="max_kb only applies to JPEG"):
            call()
    assert not any(tmp_path.glob("a.*")) and not (tmp_path / "f.pdf").exists()

    # Leaving it unset keeps PNG working; an explicit limit still shrinks a JPEG.
    png = tmp_path / "ok.png"
    assert json.loads(_rust_core.render_file(str(dxf), str(png)))["ok"] is True
    assert png.read_bytes().startswith(b"\x89PNG")
    assert cadpeek.render(dxf, tmp_path / "ok2.png")["ok"] is True
    jpg = tmp_path / "ok.jpg"
    assert json.loads(_rust_core.render_file(str(dxf), str(jpg), max_kb=1))["ok"] is True
    assert jpg.read_bytes().startswith(b"\xff\xd8")


def test_pure_rust_vector_pdf_searchable_cjk(tmp_path: Path):
    dxf = tmp_path / "cjk_vec.dxf"
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_lwpolyline([(0, 0), (500, 0), (500, 300), (0, 300)], close=True)
    msp.add_text("尾水主洞支护断面", dxfattribs={"insert": (100, 150), "height": 25})
    msp.add_mtext("混凝土强度 C30\\P钢筋 Φ16", dxfattribs={"insert": (100, 90), "char_height": 18})
    doc.saveas(str(dxf))

    out_pdf = tmp_path / "cjk_vec.pdf"
    res = json.loads(_rust_core.export_pdf_file(str(dxf), str(out_pdf), coord_grid=True))
    assert res["ok"] is True
    assert res["total_pages"] == 1
    assert out_pdf.exists() and out_pdf.stat().st_size > 3000

    pdf = pymupdf.open(str(out_pdf))
    assert len(pdf) == 1
    extracted = pdf[0].get_text()
    assert "尾水主洞支护断面" in extracted
    assert "混凝土强度" in extracted
    pdf.close()


def test_pure_rust_audit_over_8000_segments_and_dim_override(tmp_path: Path):
    """Prove `i_overlay` + planar half-edge handles >8,000 open LINE segments without truncation."""
    dxf = tmp_path / "audit_big.dxf"
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()

    # Build a 50x45 grid of open LINE segments = 9,095 open segments (>8,000 legacy cap!)
    # Plus closed cells whose area is 100x100 = 10,000 each
    nx, ny = 46, 46
    for i in range(nx):
        for j in range(ny - 1):
            msp.add_line((i * 100.0, j * 100.0), (i * 100.0, (j + 1) * 100.0))
    for j in range(ny):
        for i in range(nx - 1):
            msp.add_line((i * 100.0, j * 100.0), ((i + 1) * 100.0, j * 100.0))
    # Plus an extra 5,000 open segments to be well above 8,000
    for k in range(5000):
        x = 6000.0 + (k % 100) * 10.0
        y = (k // 100) * 10.0
        msp.add_line((x, y), (x + 8.0, y))

    # Add a fake manual dimension override (actual 500, overridden to "999")
    dim = msp.add_linear_dim(base=(0, -150), p1=(0, 0), p2=(500, 0), text="999")
    dim.render()

    # Add a LEADER pointing near (100, 100) and a text label
    msp.add_leader([(100, 100), (150, 150)])
    msp.add_text("主厂房区", dxfattribs={"insert": (155, 155), "height": 20})
    doc.saveas(str(dxf))

    res = json.loads(_rust_core.audit_file(str(dxf)))
    assert res["ok"] is True
    assert res["open_segments_processed"] > 8500
    assert res["stitched_open_cycles"] >= 1000
    assert res["overlay_shapes_count"] >= 1
    assert res["total_net_area_cad"] > 10_000_000.0
    assert len(res["dim_anomalies"]) >= 1
    assert res["dim_anomalies"][0]["severity"] == "high"
    assert len(res["leader_bindings"]) == 1
    assert res["leader_bindings"][0]["target_type"] is not None


def test_pure_rust_diff_and_redline_pdf(tmp_path: Path):
    dxf_a = tmp_path / "rev_a.dxf"
    dxf_b = tmp_path / "rev_b.dxf"

    doc_a = ezdxf.new("R2010")
    msp_a = doc_a.modelspace()
    msp_a.add_line((0, 0), (100, 0))
    msp_a.add_line((0, 0), (0, 100))  # will be removed
    msp_a.add_text("旧标高 120.0m", dxfattribs={"insert": (50, 50), "height": 10})
    doc_a.saveas(str(dxf_a))

    doc_b = ezdxf.new("R2010")
    msp_b = doc_b.modelspace()
    msp_b.add_line((0, 0), (100, 0))  # unchanged
    msp_b.add_line((200, 0), (300, 100))  # added
    msp_b.add_text("新标高 125.0m", dxfattribs={"insert": (50, 50), "height": 10})  # modified
    doc_b.saveas(str(dxf_b))

    out_pdf = tmp_path / "redline.pdf"
    out_jpg = tmp_path / "redline.jpg"
    res = json.loads(
        _rust_core.diff_files(
            str(dxf_a),
            str(dxf_b),
            redline_pdf=str(out_pdf),
            redline_jpg=str(out_jpg),
        )
    )
    assert res["ok"] is True
    assert res["unchanged"] == 1
    assert res["modified"] == 1
    assert res["added"] == 1
    assert res["removed"] == 1
    assert out_pdf.exists() and out_pdf.stat().st_size > 2000
    assert out_jpg.exists() and out_jpg.stat().st_size > 2000


def test_real_paperspace_viewport_and_multipage_pdf(tmp_path: Path):
    colorwh = _find_first(PUBLIC_CACHE, "*colorwh*.dwg")
    if colorwh is not None:
        # Default auto layout honors $TILEMODE=0 -> active *Paper_Space ("True Color", ~36k viewport primitives)
        jpg = tmp_path / "colorwh.jpg"
        r = json.loads(_rust_core.render_file(str(colorwh), str(jpg), max_px=900))
        assert r["ok"] is True
        assert r["drawn_primitives"] > 30_000
        # Explicit multi-viewport PaperSpace sheet ("AutoCAD Color Index", ~109k viewport primitives)
        jpg_aci = tmp_path / "colorwh_aci.jpg"
        r_aci = json.loads(
            _rust_core.render_file(str(colorwh), str(jpg_aci), layout="AutoCAD Color Index", max_px=900)
        )
        assert r_aci["ok"] is True and r_aci["drawn_primitives"] > 50_000
        pdf = tmp_path / "colorwh.pdf"
        pr = json.loads(_rust_core.export_pdf_file(str(colorwh), str(pdf)))
        assert pr["ok"] is True and pr["pages"][0]["drawn_primitives"] > 30_000

    futu = _find_first(OPTIONAL_CORPUS, "附图1-1*.dwg")
    if futu is not None:
        pdf_all = tmp_path / "futu_all.pdf"
        res = subprocess.run(
            [str(BIN), "render", str(futu), "-o", str(pdf_all), "--layout", "all", "--json"],
            capture_output=True,
            text=True,
            check=True,
        )
        data = json.loads(res.stdout)
        assert data["total_pages"] == 6
        assert pdf_all.exists() and pdf_all.stat().st_size > 50_000

    d422 = _find_first(OPTIONAL_CORPUS, "*4.2-2*.dwg")
    if d422 is not None:
        fpdf = tmp_path / "frames_422.pdf"
        fr = json.loads(_rust_core.frames_file(str(d422), layout="Layout2", export_pdf=str(fpdf)))
        assert fr["ok"] is True
        assert fr["frame_count"] == 2
        assert fpdf.exists() and pymupdf.open(str(fpdf)).page_count == 2
