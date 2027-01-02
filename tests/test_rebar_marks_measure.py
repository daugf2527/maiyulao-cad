"""`measure` emits annotation-level rebar marks (`rebar_marks`) with entity evidence and a
`$INSUNITS` self-consistency check from drawn column outlines (#1241).

Positive cases rebuild the structure of the private `sample_beam_plan.dxf` baseline (metre
`$INSUNITS`, millimetre geometry, 22G101 pingfa marks); negative cases make sure prose, pipe sizes,
lone labels, filtered scopes, ablation and `--only` projections never grow the field.
"""
from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path

import ezdxf
import pytest

REPO = Path(__file__).resolve().parents[1]
BIN = Path(
    os.environ.get("MAIYULAO_CAD_BIN")
    or os.environ.get("CAD_BIN")
    or str(REPO / "rust" / "cadpeek_rs" / "target" / "release" / "maiyulao-cad")
)

pytestmark = pytest.mark.skipif(not BIN.is_file(), reason=f"CLI binary missing: {BIN}")


def _measure(path: Path, *extra: str, env_extra: dict[str, str] | None = None) -> dict:
    env = dict(os.environ)
    env.update(env_extra or {})
    p = subprocess.run(
        [str(BIN), "measure", str(path), "--json", *extra],
        capture_output=True, text=True, timeout=120, env=env,
    )
    assert p.returncode == 0, p.stderr
    return json.loads(p.stdout)


def _beam_plan(tmp_path: Path, insunits: int = 6) -> tuple[Path, dict[str, str]]:
    doc = ezdxf.new("R2018", setup=True)
    doc.header["$INSUNITS"] = insunits
    msp = doc.modelspace()
    for layer in ("GRID", "BEAM-TAG", "TITLE"):
        doc.layers.add(layer)
    for k in range(5):
        msp.add_line((k * 600, 0), (k * 600, 2400), dxfattribs={"layer": "GRID"})
        msp.add_line((0, k * 600), (2400, k * 600), dxfattribs={"layer": "GRID"})
    handles: dict[str, str] = {}

    def text(key: str, s: str, at: tuple[float, float], h: float = 0.4) -> None:
        t = msp.add_text(s, height=h, dxfattribs={"layer": "BEAM-TAG", "insert": at})
        handles[key] = t.dxf.handle

    text("kl4", "KL4(3) 250×400", (680.0, 2101.2))
    text("kl4_bars", "Φ8@150/200(2) 4Φ22;2Φ20", (680.0, 2100.6))
    text("kz1", "KZ1 600×500 23Φ22 Φ10@100/200(4)", (300.0, 851.0), 0.35)
    text("kz2", "KZ2 500×700 19Φ16 Φ8@100/150(4)", (950.0, 951.0), 0.35)
    text("haunch", "KL1(2) 300×700 Y500×250", (100.0, 1301.0))
    c1 = msp.add_lwpolyline([(300, 350), (900, 350), (900, 850), (300, 850)], close=True,
                            dxfattribs={"layer": "BEAM-TAG"})
    c2 = msp.add_lwpolyline([(950, 250), (1450, 250), (1450, 950), (950, 950)], close=True,
                            dxfattribs={"layer": "BEAM-TAG"})
    handles["c1"], handles["c2"] = c1.dxf.handle, c2.dxf.handle
    msp.add_text("C40", height=0.5, dxfattribs={"layer": "TITLE", "insert": (2, 2500)})
    fp = tmp_path / f"beam_plan_{insunits}.dxf"
    doc.saveas(fp)
    return fp, handles


def _by_handle(report: dict) -> dict[str, dict]:
    return {m["handle"]: m for m in report["marks"]}


def test_beam_plan_rebar_marks_with_evidence(tmp_path: Path):
    fp, h = _beam_plan(tmp_path)
    js = _measure(fp)
    # Old measure fields keep their values and shape.
    assert js["total_linear_length"] == 28600.0  # 10 grid lines + 2 column outlines
    assert js["units"]["insunits_code"] == 6
    assert any(row["layer"] == "GRID" for row in js["by_layer"])

    rep = js["rebar_marks"]
    assert rep["basis"] == "annotation_level_no_length_no_tonnage"
    marks = _by_handle(rep)
    assert set(marks) == {h["kl4"], h["kl4_bars"], h["kz1"], h["kz2"], h["haunch"]}
    assert rep["mark_count"] == 5 and rep["degraded_count"] == 1
    for m in marks.values():
        assert m["layer"] == "BEAM-TAG" and len(m["bbox"]) == 4 and m["raw"]

    kl4 = marks[h["kl4"]]["member"]
    assert (kl4["code"], kl4["family"], kl4["spans"], kl4["section_mm"]) == ("KL4", "beam", 3, [250, 400])
    bars = marks[h["kl4_bars"]]
    assert bars["member_handle"] == h["kl4"]
    (stirrup,) = bars["stirrups"]
    assert (stirrup["diameter_mm"], stirrup["spacing_mm"], stirrup["spacing_non_dense_mm"], stirrup["legs"]) == (8, 150, 200, 2)
    assert stirrup["unit_weight_kg_per_m"] == 0.395
    assert [(g["count"], g["diameter_mm"], g["position"]) for g in bars["longitudinal"]] == [
        (4, 22, "top"), (2, 20, "bottom")]
    assert bars["longitudinal"][0]["unit_weight_kg_per_m"] == 2.98

    kz1 = marks[h["kz1"]]
    assert kz1["member"]["section_mm"] == [600, 500]
    assert [(g["count"], g["position"]) for g in kz1["longitudinal"]] == [(23, "all")]
    assert not kz1["degraded"]

    haunch = marks[h["haunch"]]
    assert haunch["degraded"] and haunch["degraded_reasons"] == ["unparsed_token"]
    assert haunch["unparsed_tokens"] == ["Y500×250"]

    unit = rep["unit_consistency"]
    assert (unit["status"], unit["header_insunits"], unit["implied_unit"]) == ("conflict", 6, "Millimeters")
    assert unit["suggested_length_scale_to_m"] == 0.001
    assert unit["evidence_count"] == 2
    assert {(e["mark_handle"], e["outline_handle"]) for e in unit["evidence"]} == {
        (h["kz1"], h["c1"]), (h["kz2"], h["c2"])}


def test_mm_header_is_consistent(tmp_path: Path):
    fp, _ = _beam_plan(tmp_path, insunits=4)
    unit = _measure(fp)["rebar_marks"]["unit_consistency"]
    assert unit["status"] == "consistent"
    assert "suggested_length_scale_to_m" not in unit and "message" not in unit


def test_scope_ablation_and_only_projection_skip_marks(tmp_path: Path):
    fp, _ = _beam_plan(tmp_path)
    assert "rebar_marks" not in _measure(fp, "--layer", "GRID")
    assert "rebar_marks" not in _measure(fp, env_extra={"MAIYULAO_DISABLE_DOMAIN_LEXICONS": "1"})
    assert "rebar_marks" not in _measure(fp, "--only", "lengths")
    assert "rebar_marks" in _measure(fp, "--bbox", "600,2000,1200,2200")


def test_non_rebar_drawing_has_no_rebar_marks(tmp_path: Path):
    doc = ezdxf.new("R2018", setup=True)
    doc.header["$INSUNITS"] = 4
    msp = doc.modelspace()
    for i, s in enumerate(["Φ100 PVC", "DN100", "C40", "L2", "KZ1", "kl4(3) 250×400", "Φ@200", "1:100"]):
        msp.add_text(s, height=2.5, dxfattribs={"insert": (0, i * 10)})
    msp.add_lwpolyline([(0, 0), (600, 0), (600, 500), (0, 500)], close=True)
    fp = tmp_path / "no_rebar.dxf"
    doc.saveas(fp)
    assert "rebar_marks" not in _measure(fp)


def test_semicolon_splits_top_and_bottom_without_plain_top_bars(tmp_path: Path):
    """#1770: `(2Φ12);4Φ22`, `;3Φ18` and `G4Φ12;4Φ22` keep the bars after `;` at the bottom.

    A stirrup split off by its own `;` (`Φ10@100(4);2Φ25;4Φ25`) still reads top/bottom, and an
    erection group after `;` is kept but flagged for review.
    """
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4
    msp = doc.modelspace()
    texts = {
        "KL1": "KL1(2) 250x500\\PΦ8@100/200(2)\\P(2Φ12);4Φ22",
        "L2": "L2(1) 200x400\\PΦ8@200(2)\\P;3Φ18",
        "KL5": "KL5(2) 250x500\\PΦ8@100/200(2)\\PG4Φ12;4Φ22",
        "KL9": "KL9(2) 250x500\\PΦ8@100/200(2)\\P2Φ20+(2Φ12);4Φ22",
        "KL3": "KL3(2) 300x700\\PΦ10@100(4);2Φ25;4Φ25",
        "KL7": "KL7(2) 250x500\\PΦ8@100/200(2)\\P2Φ20;(2Φ12)",
    }
    for i, s in enumerate(texts.values()):
        msp.add_mtext(s, dxfattribs={"char_height": 300, "insert": (i * 6000, 2000)})
    fp = tmp_path / "rebar_22g101.dxf"
    doc.saveas(fp)

    marks = {m["member"]["code"]: m for m in _measure(fp)["rebar_marks"]["marks"]}
    got = {
        code: (m.get("degraded_reasons", []), m.get("unparsed_tokens", []),
               [(g["count"], g["diameter_mm"], g.get("position"), g.get("role")) for g in m["longitudinal"]])
        for code, m in marks.items()
    }
    assert got == {
        "KL1": ([], [], [(2, 12, None, "erection"), (4, 22, "bottom", None)]),
        "L2": ([], [], [(3, 18, "bottom", None)]),
        "KL5": ([], [], [(4, 12, None, "side_construction"), (4, 22, "bottom", None)]),
        "KL9": ([], [], [(2, 20, "top", None), (2, 12, None, "erection"), (4, 22, "bottom", None)]),
        "KL3": ([], [], [(2, 25, "top", None), (4, 25, "bottom", None)]),
        "KL7": (["erection_in_bottom_segment"], [], [(2, 20, "top", None), (2, 12, None, "erection")]),
    }
    assert all(m["degraded"] == bool(m.get("degraded_reasons")) for m in marks.values())
