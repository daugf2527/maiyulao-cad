# -*- coding: utf-8 -*-
"""Smoke tests verifying zero-coupling config, decoding, OCS bbox fix, FastPyMuPdfBackend & SDK."""

from pathlib import Path
import pytest

ezdxf = pytest.importorskip("ezdxf")

from cadpeek import decode_cad_text, doctor, inspect_cad, export_pdf, search_cad


def test_decode_chinese_and_rebar():
    assert decode_cad_text(r"\M+5B1AC\M+5C6C6") == "爆破"
    assert decode_cad_text("%%13216@200 %%c50 %%d90 %%p2 %%u下划线%%u") == "Φ(Ⅲ)16@200 Ø50 °90 ±2 下划线"
    assert decode_cad_text(r"\U+2162类围岩") == "Ⅲ类围岩"


def test_ocs_mirrored_and_sdk_end_to_end(tmp_path: Path):
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    # Normal frame at X=[100..520], Y=[100..397]
    msp.add_lwpolyline([(100, 100), (520, 100), (520, 397), (100, 397)], close=True)
    # Mirrored circle (extrusion Z=-1): OCS center (-300, 250) -> WCS center (+300, 250)
    msp.add_circle((-300, 250), radius=40, dxfattribs={"extrusion": (0, 0, -1)})
    msp.add_text("%%13220@150 爆破设计图", dxfattribs={"insert": (200, 350), "height": 12})
    dxf_path = tmp_path / "sample.dxf"
    doc.saveas(dxf_path)

    info = inspect_cad(dxf_path, preview=tmp_path / "preview.jpg", cache_dir=tmp_path / "cache")
    bb = info["geometry"]["bbox"]
    assert 95 <= bb["xmin"] <= 105 and 515 <= bb["xmax"] <= 525, f"Mirrored OCS broke bbox: {bb}"
    assert (tmp_path / "preview.jpg").stat().st_size > 2000

    hits = search_cad(dxf_path, r"Φ\(Ⅲ\)", cache_dir=tmp_path / "cache")
    assert len(hits["text_hits"]) == 1

    pdf_out = export_pdf(dxf_path, tmp_path / "sample.pdf", cache_dir=tmp_path / "cache")
    assert pdf_out.exists() and pdf_out.stat().st_size > 1000


def test_doctor_structure():
    info = doctor()
    assert "python" in info and "dependencies" in info and "cache_dir" in info
