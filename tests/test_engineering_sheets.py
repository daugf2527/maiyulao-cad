"""Verify native witnesses, review-before-write and physical vector paths."""

import json
import math

import ezdxf
import pytest
from test_edit_drawing import ROOT, run

import cadpeek

SHEET = ROOT / "examples/opening-sheet.json"
MM = 25.4 / 72


@pytest.mark.parametrize("ext", ["dwg", "dxf"])
def test_review_bind_reopen_and_plot(tmp_path, ext):
    p, bound, changed = (
        tmp_path / f"{name}.{ext}" for name in ("src", "bound", "changed")
    )
    receipt = run("annotate", "--create", SHEET, "-o", p, "--json")
    h = next(e["handle_hex"] for e in receipt["entities"] if e["id"] == "width")
    original = p.read_bytes()
    proposal = cadpeek.query_entities(p, suggest_links=h)
    assert proposal == run("query", p, "--suggest-links", h, "--json")
    assert p.read_bytes() == original
    assert proposal["status"] == "review_required"
    assert proposal["witnesses"] == [[2000, 0], [2900, 0]]
    assert len(proposal["evidence"]) == 8
    assert proposal["sector"]["tip"] == pytest.approx([2000, 1140])
    request = proposal["proposal"]
    assert request["snapshot_version"] == receipt["snapshot_version"]
    assert len(request["operations"][0]["targets"]) == 5
    update = {
        "op": "set_parameter",
        "parameter": "width",
        "handle_hex": h,
        "value": 1000,
    }
    with pytest.raises(ValueError, match="no persistent parameter"):
        cadpeek.edit_drawing(p, {**request, "operations": [update]}, changed)
    assert not changed.exists()
    bind = run("annotate", p, "--edit", "-", "-o", bound, "--json", stdin=json.dumps(request))
    assert (
        run("query", bound, "--suggest-links", h, "--json")["status"] == "already_bound"
    )
    with pytest.raises(
        (ValueError, RuntimeError), match="InputChanged|query --instances"
    ):
        cadpeek.edit_drawing(bound, request, changed)
    assert not changed.exists()
    result = cadpeek.edit_drawing(
        bound,
        {"snapshot_version": bind["snapshot_version"], "operations": [update]},
        changed,
    )
    assert result["associations_updated"] and result["readback_verified"]
    dims = run("inspect", changed, "--layout", "Model", "--json")["inspect"]["dims"]
    assert sorted(d["measured_cad"] for d in dims) == [45, 1000, 2000, 6000]
    (arc,) = cadpeek.query_entities(changed, layout="Model", types=["ARC"])["entities"]
    assert arc["bbox"] == pytest.approx([2000, 240, 3000, 1240])
    if ext == "dxf":
        doc = ezdxf.readfile(changed)
        audit = doc.audit()
        assert not audit.errors and not audit.fixes
        model = doc.modelspace()
        assert model.query("LEADER").first.dxf.has_arrowhead
        ml = model.query("MULTILEADER").first
        assert (
            ml.get_mtext_content() == "WALL" and len(ml.context.leaders[0].lines) == 2
        )
        assert len(model.query("ACAD_TABLE")) == 1
        assert model.query("INSERT").first.get_attrib_text("LEVEL") == "+0.000"
        (angle,) = [d for d in model.query("DIMENSION") if d.dimtype == 5]
        assert angle.get_measurement() == pytest.approx(45)
        assert angle.dxf.actual_measurement == pytest.approx(math.pi / 4)
        assert any(e.dxftype() == "ARC" for e in angle.virtual_entities())
    pdf = tmp_path / "sheet.pdf"
    (page,) = cadpeek.export_pdf(changed, pdf, layout="A4", plot=True)["pages"]
    assert page["physical_plot"] and page["text_drawn"] >= 17
    assert [page[k] * MM for k in ("width_pt", "height_pt")] == pytest.approx(
        [297, 210]
    )


@pytest.mark.parametrize("duplicate", [True, False])
def test_no_guessing(tmp_path, duplicate):
    p = tmp_path / "incomplete.dxf"
    spec = json.loads(SHEET.read_text())
    if duplicate:
        spec["entities"].append(next(e for e in spec["entities"] if e["type"] == "arc"))
    else:
        spec["entities"][10]["to"] = [2000, 1139]
    rows = cadpeek.create_drawing(spec, p)["entities"]
    h = next(row["handle_hex"] for row in rows if row["id"] == "width")
    result = cadpeek.query_entities(p, suggest_links=h)
    assert result["proposal"] is None
    assert result["status"] == ("ambiguous" if duplicate else "incomplete")
    assert len(result["evidence"][-1]["handles"]) == (2 if duplicate else 0)
    with pytest.raises(ValueError, match="filters"):
        cadpeek.query_entities(p, suggest_links=h, types=["LINE"])


def test_equal_numeric_attributes_require_a_choice(tmp_path):
    p = tmp_path / "labels.dxf"
    spec = json.loads((ROOT / "examples/parametric-opening.json").read_text())
    spec["operations"].pop()
    spec["entities"].append({"type": "insert", "at": [2280, 690], "block": "Label"})
    h = cadpeek.create_drawing(spec, p)["changes"][-1]["handle_hex"]
    v = cadpeek.query_entities(p, suggest_links=h)
    assert len(v["optional_attributes"]) == 2
    assert not any(
        t["field"] == "attribute" for t in v["proposal"]["operations"][0]["targets"]
    )
    chosen = v["optional_attributes"][0]["target"]
    request = v["proposal"]
    request["operations"][0]["targets"].append(chosen)
    request["operations"].append(
        {"op": "set_parameter", "handle_hex": h, "parameter": "width", "value": 1050}
    )
    out = tmp_path / "changed.dxf"
    cadpeek.edit_drawing(p, request, out)
    for ins in ezdxf.readfile(out).modelspace().query("INSERT"):
        expected = "1050" if ins.dxf.handle == chosen["of"] else "900"
        assert ins.get_attrib_text("WIDTH") == expected


def test_angle_across_zero_and_invalid_notes(tmp_path):
    p = tmp_path / "angle.dxf"
    spec = {
        "type": "dimension",
        "mode": "angular",
        "vertex": [0, 0],
        "from": [10, 10],
        "to": [10, -10],
        "offset": 8,
    }
    cadpeek.create_drawing({"units": "mm", "entities": [spec]}, p)
    dim = ezdxf.readfile(p).modelspace().query("DIMENSION").first
    assert dim.get_measurement() == pytest.approx(90)
    arcs = [e for e in dim.virtual_entities() if e.dxftype() == "ARC"]
    # acadrust's AutoCAD-faithful angular block breaks the arc around DIMTAD=0
    # text and sets the ends back by the closed arrowheads, wrapping across 0 deg.
    assert len(arcs) == 2
    first, second = sorted(arcs, key=lambda a: 0 if a.dxf.start_angle > 180 else 1)
    assert (first.dxf.radius, second.dxf.radius) == pytest.approx((8, 8))
    assert 315 < first.dxf.start_angle < first.dxf.end_angle < 360
    assert 0 < second.dxf.start_angle < second.dxf.end_angle < 45
    assert first.dxf.start_angle - 315 == pytest.approx(45 - second.dxf.end_angle)
    assert 360 - first.dxf.end_angle == pytest.approx(second.dxf.start_angle)
    out = tmp_path / "bad.dxf"
    for item in [
        {**spec, "to": [-10, -10]},
        {**spec, "offset": 0},
        {"type": "leader", "points": [[0, 0], [0, 0]]},
        {
            "type": "table",
            "at": [0, 0],
            "cells": [["a"], ["b", "c"]],
            "row_height": 12,
            "column_width": 20,
        },
    ]:
        with pytest.raises(ValueError):
            cadpeek.create_drawing({"units": "mm", "entities": [item]}, out)
        assert not out.exists()


def scale_sheet(units="mm"):
    length = 1000 if units == "mm" else 1
    return {
        "units": units,
        "layers": [
            {"name": "Ink", "color": 1, "lineweight": 50},
            {"name": "Guide", "color": 3, "plot": False},
        ],
        "entities": [
            {"type": "line", "layer": "Ink", "from": [0, 0], "to": [length, 0]},
            {"type": "line", "layer": "Guide", "from": [0, 0], "to": [length, length]},
        ],
        "layouts": [
            {
                "name": f"P{n}",
                "paper_mm": [210, 148],
                "plot_offset_mm": [3, 2],
                "viewports": [
                    {
                        "center": [105, 74],
                        "size": [180, 130],
                        "locked": True,
                        "view_center": [length / 2, 0],
                        "scale": n,
                    }
                ],
            }
            for n in (50, 25)
        ],
    }


@pytest.mark.parametrize("ext,units", [("dwg", "mm"), ("dxf", "m")])
def test_physical_plot_does_not_scale_pens(tmp_path, ext, units):
    pdf = pytest.importorskip("pymupdf")
    p, out = tmp_path / f"sample.{ext}", tmp_path / "plot.pdf"
    cadpeek.create_drawing(scale_sheet(units), p)
    result = run("render", p, "--layout", "all", "--plot", "-o", out, "--json")
    assert result["total_pages"] == 2
    with pdf.open(out) as doc:
        for page, info in zip(doc, result["pages"], strict=True):
            assert not page.get_images()
            (line,) = [d for d in page.get_drawings() if d["type"] == "s"]
            length = 1000 / int(info["layout"][1:])
            assert line["rect"].width * MM == pytest.approx(length, abs=0.0001)
            assert line["rect"].x0 * MM == pytest.approx(108 - length / 2)
            assert line["rect"].y0 * MM == pytest.approx(72)
            assert line["width"] * MM == pytest.approx(0.50)


def test_clipped_hairline_and_no_double_scaling(tmp_path):
    pdf = pytest.importorskip("pymupdf")
    spec = scale_sheet()
    sheet = spec["layouts"][0]
    sheet["viewports"][0]["size"] = [12, 40]
    spec["entities"][0]["lineweight"] = 0
    p, out = tmp_path / "clip.dxf", tmp_path / "clip.pdf"
    sheet["plot_scale"] = "1:50"
    with pytest.raises(ValueError, match="plot_scale"):
        cadpeek.create_drawing(spec, p)
    assert not p.exists()
    sheet["plot_scale"] = "1:1"
    cadpeek.create_drawing(spec, p)
    cadpeek.export_pdf(p, out, layout="P50", plot=True)
    with pdf.open(out) as doc:
        drawings = doc[0].get_drawings(extended=True)
        (clip,) = [d["scissor"] for d in drawings if d["type"] == "clip"]
        assert [n * MM for n in clip] == pytest.approx([102, 52, 114, 92])
        (pen,) = [d for d in drawings if d["type"] == "s"]
        assert pen["width"] == 0
        assert pen["rect"].width * MM == pytest.approx(20)


@pytest.mark.parametrize("named", [True, False])
def test_plot_styles_are_explicit_and_not_clamped(tmp_path, named):
    pdf = pytest.importorskip("pymupdf")
    p, out = tmp_path / "ink.dwg", tmp_path / "pens.pdf"
    style = tmp_path / ("ink.stb" if named else "ink.ctb")
    style.write_text(f"""description="pens
aci_table_available={"FALSE" if named else "TRUE"}
scale_factor=1.0
apply_factor=FALSE
custom_lineweight_display_units=0
custom_lineweight_table{{
 0=1.20
}}
plot_style{{
 0{{
  name="{"Heavy" if named else "Color_1"}
  color=-1023410176
  mode_color=-1023410176
  color_policy=5
  lineweight=1
  screen=100
 }}
}}
""")
    spec = scale_sheet()
    spec["layouts"][0]["plot_style"] = style.name
    cadpeek.create_drawing(spec, p)
    with pytest.raises(ValueError, match="supply"):
        cadpeek.export_pdf(p, out, layout="P50", plot=True)
    assert not out.exists()
    extra = ["--stb-layers", json.dumps({"Ink": "Heavy"})] if named else []
    run("render", p, "-o", out, "--layout", "P50", "--plot", "--ctb", style, *extra, "--json")
    with pdf.open(out) as doc:
        (line,) = [d for d in doc[0].get_drawings() if d["type"] == "s"]
        assert line["width"] * MM == pytest.approx(1.2)
        assert line["color"] == (0, 0, 0)
