# -*- coding: utf-8 -*-
"""Smoke tests verifying thin cadpeek._rust_core SDK & native CLI end-to-end."""

from pathlib import Path
import pytest

ezdxf = pytest.importorskip("ezdxf")

from cadpeek import clear_doc_cache, crop_cad, export_pdf, inspect_cad, query_entities, version


def test_decode_chinese_and_rebar_via_rust(tmp_path: Path):
    doc = ezdxf.new("R2010")
    doc.styles.add("REBAR_SHX", font="tssdeng.shx")
    msp = doc.modelspace()
    msp.add_text(r"\M+5B1AC\M+5C6C6", dxfattribs={"insert": (10, 10), "height": 5})
    msp.add_text(
        "%%13216@200 %%c50 %%d90 %%p2 %%u下划线%%u",
        dxfattribs={"insert": (10, 30), "height": 5, "style": "REBAR_SHX"},
    )
    msp.add_text(r"\U+2162类围岩", dxfattribs={"insert": (10, 50), "height": 5})
    p = tmp_path / "decode.dxf"
    doc.saveas(str(p))

    info = inspect_cad(p)
    texts = [t["text"] for t in info.get("texts", [])]
    joined = " ".join(texts)
    assert "爆破" in joined
    assert "Φ(Ⅲ)16@200 Ø50 °90 ±2 下划线" in joined
    assert "Ⅲ类围岩" in joined


def test_ocs_mirrored_and_sdk_end_to_end(tmp_path: Path):
    clear_doc_cache()
    doc = ezdxf.new("R2010")
    doc.styles.add("REBAR_SHX", font="tssdeng.shx")
    msp = doc.modelspace()
    msp.add_lwpolyline([(100, 100), (520, 100), (520, 397), (100, 397)], close=True)
    msp.add_circle((-300, 250), radius=40, dxfattribs={"extrusion": (0, 0, -1)})
    msp.add_text(
        "%%13220@150 爆破设计图",
        dxfattribs={"insert": (200, 350), "height": 12, "style": "REBAR_SHX"},
    )
    dxf_path = tmp_path / "sample.dxf"
    doc.saveas(dxf_path)

    info = inspect_cad(dxf_path)
    bb = info["bbox"]
    assert 95 <= bb["xmin"] <= 105 and 515 <= bb["xmax"] <= 525, f"Mirrored OCS broke bbox: {bb}"

    jpg_path = tmp_path / "preview.jpg"
    crop_cad(dxf_path, jpg_path)
    assert jpg_path.stat().st_size > 2000

    hits = query_entities(dxf_path, types=["TEXT"])
    assert any("Φ(Ⅲ)20@150" in (e.get("text") or "") for e in hits.get("entities", []))

    pdf_out = tmp_path / "sample.pdf"
    export_pdf(dxf_path, pdf_out)
    assert pdf_out.exists() and pdf_out.stat().st_size > 1000


def test_version_string():
    v = version()
    assert isinstance(v, str) and "acadrust" in v
