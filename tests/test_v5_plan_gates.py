# -*- coding: utf-8 -*-
"""v5 first-principles verification gates (fix_plan_v5 §1–§7, §9–§10).

Covers:
  §1  Unbounded R-tree loop noding (zero 60,000 cliff), honest budget-exceeded
      degradation (`null` areas + `degraded: true`), `truncated` vs `loops_incomplete`.
  §2  Space-aware unit resolution (`Model` -> `$INSUNITS`, PaperSpace -> `PlotSettings`),
      `measure` defaulting to `Model` space (`layout_selection_reason` +
      `active_layout_per_tilemode`), and §2.4 three-part PaperSpace viewport breakdown
      (all 9 synthetic acceptance cases + real `blocks_and_tables_-_metric.dwg`).
  §3  `$DWGCODEPAGE`-aware `%%nnn` decoding + global C1 control-character elimination
      across synthetic cases and all 15 public DWGs.
  §4  SHX glyph-first rebar classification (disk `.shx` geometry overrides filename) +
      narrowed whitelist (`tssd*` with `rebar_font_inferred_by_name=true`, `gbenor` excluded).
  §5  Non-plotting layer exclusion (`Defpoints` & `Layer.plot=false` excluded by default,
      surfaced via `excluded_nonplot_layers`, reversible via `--include-nonplot-layers`)
      + `sample_AC1015.dwg` XCLIP circle recovery.
  §6/§10 Protocol `DIMPOST` unit-suffix recall (`scale_source: "dimpost"`, `medium`/`high`
      corroboration, unit-note-alone rejection, and all 3 mandatory conflict/prefix guardrails).
"""
from __future__ import annotations

import json
import math
import os
import struct
import subprocess
from pathlib import Path

import pytest

ezdxf = pytest.importorskip("ezdxf")

REPO_ROOT = Path(__file__).resolve().parent.parent
PUBLIC_DIR = REPO_ROOT / "tests" / "fixtures" / "public_dwgs"
CLI_BIN = Path(
    os.environ.get("MAIYULAO_CAD_BIN")
    or os.environ.get("CAD_BIN")
    or os.environ.get("CADPEEK_CLI_BIN")
    or str(REPO_ROOT / "rust" / "cadpeek_rs" / "target" / "release" / "maiyulao-cad")
)


def _cli(*args: str, env_extra: dict[str, str] | None = None, timeout: int = 60) -> dict:
    assert CLI_BIN.is_file(), f"Release CLI binary not found at {CLI_BIN}"
    env = os.environ.copy()
    if env_extra:
        env.update(env_extra)
    proc = subprocess.run([str(CLI_BIN), *args], capture_output=True, text=True, timeout=timeout, env=env)
    assert proc.returncode == 0, f"CLI failed ({proc.returncode}): {proc.stderr}\n{proc.stdout}"
    return json.loads(proc.stdout)


def _build_unifont_shx(info: str, above: int, below: int, glyphs: list[tuple[int, bytes]]) -> bytes:
    buf = bytearray(b"AutoCAD-86 unifont 1.0\r\n\x1a")
    buf.extend(struct.pack("<I", len(glyphs) + 1))
    info_blk = info.encode("ascii") + bytes([0, above, below, 0, 0])
    buf.extend(struct.pack("<H", len(info_blk)))
    buf.extend(info_blk)
    for code, raw in glyphs:
        buf.extend(struct.pack("<HH", code, len(raw)))
        buf.extend(raw)
    return bytes(buf)


def _add_dim_with_style(
    doc,
    msp,
    p1: tuple[float, float],
    p2: tuple[float, float],
    base: tuple[float, float],
    *,
    style_name: str = "S_TEST",
    dimlfac: float = 1.0,
    dimpost: str = "<>",
    override_text: str | None = None,
) -> None:
    if style_name not in doc.dimstyles:
        ds = doc.dimstyles.new(style_name)
        ds.dxf.dimlfac = dimlfac
        ds.dxf.dimpost = dimpost
    ov: dict[str, object] = {"dimlfac": dimlfac}
    if dimpost and dimpost != "<>":
        ov["dimpost"] = dimpost
    dim = msp.add_linear_dim(
        base=base,
        p1=p1,
        p2=p2,
        dimstyle=style_name,
        text=override_text if override_text is not None else "<>",
        override=ov,
    )
    dim.render()


# ---------------------------------------------------------------------------
# §1: Loop noding cliff removal + honest degradation + truncated split
# ---------------------------------------------------------------------------
def test_v5_s1_no_60k_noding_cliff_and_honest_degradation(tmp_path: Path) -> None:
    """6000x4000 outer room (24,000,000) + 1,000 / 61,000 / 200,000 non-closing stray segments."""
    for n_stray in (1_000, 61_000, 200_000):
        dxf_path = tmp_path / f"noding_{n_stray}.dxf"
        lines = [
            "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1021\n9\n$INSUNITS\n70\n4\n0\nENDSEC\n",
            "0\nSECTION\n2\nENTITIES\n",
            # Outer 6000 x 4000 room built from 4 open LINEs
            "0\nLINE\n8\n0\n10\n0\n20\n0\n30\n0\n11\n6000\n21\n0\n31\n0\n",
            "0\nLINE\n8\n0\n10\n6000\n20\n0\n30\n0\n11\n6000\n21\n4000\n31\n0\n",
            "0\nLINE\n8\n0\n10\n6000\n20\n4000\n30\n0\n11\n0\n21\n4000\n31\n0\n",
            "0\nLINE\n8\n0\n10\n0\n20\n4000\n30\n0\n11\n0\n21\n0\n31\n0\n",
        ]
        # Disjoint non-closing stray ticks outside the room
        for i in range(n_stray):
            x = 10000.0 + (i % 500) * 20.0
            y = (i // 500) * 20.0
            lines.append(f"0\nLINE\n8\n0\n10\n{x}\n20\n{y}\n30\n0\n11\n{x + 5.0}\n21\n{y}\n31\n0\n")
        lines.append("0\nENDSEC\n0\nEOF\n")
        dxf_path.write_text("".join(lines), encoding="ascii")

        meas = _cli("measure", str(dxf_path), "--json")
        loops = _cli("measure", str(dxf_path), "--loops", "--no-vertices", "--json")
        assert meas["total_gross_area"] == pytest.approx(24_000_000.0, rel=1e-6)
        assert meas["total_net_area"] == pytest.approx(24_000_000.0, rel=1e-6)
        assert meas["degraded"] is False
        assert meas["loops_incomplete"] is False
        assert loops["total"] == 1
        assert loops["truncated"] is False
        assert loops["loops_incomplete"] is False
        assert loops["degraded"] is False

    # Honest degradation when wall-clock budget is exceeded (`CADPEEK_NODING_BUDGET_MS=0`)
    dxf_1k = tmp_path / "noding_1000.dxf"
    deg = _cli("measure", str(dxf_1k), "--json", env_extra={"CADPEEK_NODING_BUDGET_MS": "0"})
    deg_lp = _cli(
        "measure", str(dxf_1k), "--loops", "--no-vertices", "--json",
        env_extra={"CADPEEK_NODING_BUDGET_MS": "0"},
    )
    assert deg["total_gross_area"] is None
    assert deg["total_net_area"] is None
    assert deg["degraded"] is True
    assert deg["loops_incomplete"] is True
    assert any("loop_noding_budget_exceeded" in r for r in deg["degraded_reasons"])
    assert deg["total_gross_area_lower_bound"] is not None
    # `truncated` strictly reflects pagination (`returned < total`), NOT noding incompleteness
    assert deg_lp["truncated"] is False
    assert deg_lp["loops_incomplete"] is True
    assert deg_lp["degraded"] is True


def test_v5_s1_canteen_room_recovery_and_cross_verb_conservation() -> None:
    dwg = PUBLIC_DIR / "canteen.dwg"
    meas = _cli("measure", str(dwg), "--json")
    loops = _cli("measure", str(dwg), "--loops", "--no-vertices", "--limit", "50", "--json")
    aud = _cli("audit", str(dwg), "--json")
    for result in (meas, loops, aud):
        assert "acis_region_geometry_omitted(20)" in result["degraded_reasons"]
        assert result["loops_incomplete"] is True
        assert result["area_certainty"] == "partial"
    assert meas["total_net_area"] is loops["total_net_area"] is aud["total_net_area_cad"] is None
    assert meas["total_gross_area_lower_bound"] > 2.0e9
    assert loops["total"] > 10_000
    assert loops["truncated"] is True  # pagination: limit=50 < total


# ---------------------------------------------------------------------------
# §2 & §2.4: Space units, measure default Model, and all 9 PaperSpace viewport cases
# ---------------------------------------------------------------------------
def _make_ps_doc(
    *,
    model_insunits: int = 6,
    paper_units_mm: bool = True,
    tilemode: int = 0,
):
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = model_insunits
    doc.header["$TILEMODE"] = tilemode
    doc.header["$MEASUREMENT"] = 1 if paper_units_mm else 0
    psp = doc.layouts.get("Layout1")
    # PlotSettings paper_units: 0 = Inches, 1 = Millimeters
    psp.dxf.plot_paper_units = 1 if paper_units_mm else 0
    return doc, doc.modelspace(), psp


def _add_vp(
    psp,
    *,
    center: tuple[float, float],
    size: tuple[float, float],
    view_center: tuple[float, float],
    view_height: float,
    status: int = 2,
    twist_deg: float = 0.0,
    view_dir: tuple[float, float, float] = (0.0, 0.0, 1.0),
    perspective: bool = False,
):
    vp = psp.add_viewport(
        center=center,
        size=size,
        view_center_point=view_center,
        view_height=view_height,
    )
    vp.dxf.status = status
    vp.dxf.view_twist_angle = twist_deg
    vp.dxf.view_direction_vector = view_dir
    if perspective:
        vp.dxf.flags = int(vp.dxf.get("flags", 0)) | 1
    return vp


@pytest.mark.parametrize("model, paper, override, ratio", [
    (0, 1, [], "unknown"), (6, 2, [], "unknown"), (0, 1, ["--unit", "m"], "1:100"),
])
def test_viewport_scale_requires_physical_units(tmp_path, model, paper, override, ratio):
    doc, msp, psp = _make_ps_doc(model_insunits=model)
    psp.dxf.plot_paper_units = paper
    msp.add_lwpolyline([(0, 0), (10, 0), (10, 10), (0, 10)], close=True)
    _add_vp(psp, center=(300, 300), size=(200, 200), view_center=(5, 5), view_height=20.)
    drawing = tmp_path / "units.dxf"
    doc.saveas(drawing)
    for mode in ([], ["--loops"]):
        row = _cli("measure", str(drawing), "--layout", "Layout1", "--json", *override, *mode)
        vp, = row["viewports"]
        assert vp["lambda"] == pytest.approx(10.)
        assert vp["scale_ratio"] == ratio
        assert row.get("total_net_area_m2") is None
        assert row["area_m2_confidence"] == "unavailable"
        assert vp["model"]["total_net_area"] == pytest.approx(100.)
        if paper == 2:
            assert row["units"]["name"] == "Pixels" and row["units"]["to_mm"] is None
        if not model and not override:
            assert vp["model"].get("total_net_area_m2") is None


def test_v5_s2_real_blocks_and_tables_model_default_and_explicit_paperspace() -> None:
    dwg = PUBLIC_DIR / "blocks_and_tables_-_metric.dwg"
    # Default measure -> Model space (Meters, ~238.226)
    m_def = _cli("measure", str(dwg), "--json")
    assert m_def["active_layout"] == "Model"
    assert m_def["layout_selection_reason"] == "measure_defaults_to_model_space"
    assert m_def["active_layout_per_tilemode"] == "ISO A1"
    assert m_def["units"]["name"] == "Meters"
    assert m_def["units_source"] == "insunits"
    assert m_def["total_gross_area"] == pytest.approx(238.2258, rel=1e-3)

    # Explicit PaperSpace -> §2.4 three-part output, never mixing mm and m
    m_ps = _cli("measure", str(dwg), "--layout", "ISO A1", "--json")
    assert m_ps["active_layout"] == "ISO A1"
    assert m_ps["layout_selection_reason"] == "explicit_arg"
    assert m_ps["units"]["name"] == "Millimeters"
    assert m_ps["units_source"] == "plot_settings"
    assert m_ps["paper"]["units"] == "Millimeters"
    assert m_ps["paper"]["units_source"] == "plot_settings"
    assert m_ps["paper"]["total_gross_area"] == pytest.approx(442_980.37, rel=1e-3)
    assert len(m_ps["viewports"]) == 2
    assert all(vp["scale_ratio"] == "1:50" for vp in m_ps["viewports"])
    assert m_ps["model_visible_union"]["units"] == "Meters"
    assert m_ps["model_visible_union"]["total_gross_area"] == pytest.approx(238.2258, rel=1e-3)
    assert m_ps.get("total_net_area_m2") is None  # PaperSpace never reports mm² as m²!


def test_v5_s2_4_paperspace_viewport_nine_acceptance_cases(tmp_path: Path) -> None:
    # Case 1 + Case 9a: Single 1:100 viewport over 10x10 m room + native 841x594 mm A1 sheet frame
    doc, msp, psp = _make_ps_doc(model_insunits=6, paper_units_mm=True)
    msp.add_lwpolyline([(0, 0), (10, 0), (10, 10), (0, 10)], close=True)
    psp.add_lwpolyline([(0, 0), (841, 0), (841, 594), (0, 594)], close=True)
    # 1:100 with paper=mm, model=m => lambda = 10 mm / 1 m = 10 => vp_h=200mm, view_h=20m
    _add_vp(psp, center=(300, 300), size=(200, 200), view_center=(5, 5), view_height=20.0)
    p1 = tmp_path / "vp_case1.dxf"
    doc.saveas(str(p1))
    r1 = _cli("measure", str(p1), "--layout", "Layout1", "--json")
    assert r1["paper"]["units"] == "Millimeters"
    assert r1["paper"]["units_source"] == "plot_settings"
    assert r1["paper"]["total_gross_area"] == pytest.approx(841 * 594, rel=1e-6)
    assert len(r1["viewports"]) == 1
    vp0 = r1["viewports"][0]
    assert vp0["scale_ratio"] == "1:100"
    assert vp0["model"]["total_gross_area"] == pytest.approx(100.0, rel=1e-6)
    assert vp0["paper_projected_gross_area"] == pytest.approx(10_000.0, rel=1e-6)
    assert r1["model_visible_union"]["total_gross_area"] == pytest.approx(100.0, rel=1e-6)

    # Case 2: Two overlapping viewports (1:100 + 1:50) viewing the SAME 10x10 m room -> union == 100 (NOT 200!)
    doc2, msp2, psp2 = _make_ps_doc(model_insunits=6, paper_units_mm=True)
    msp2.add_lwpolyline([(0, 0), (10, 0), (10, 10), (0, 10)], close=True)
    _add_vp(psp2, center=(200, 200), size=(200, 200), view_center=(5, 5), view_height=20.0)  # 1:100
    _add_vp(psp2, center=(600, 200), size=(400, 400), view_center=(5, 5), view_height=20.0)  # 1:50
    p2 = tmp_path / "vp_case2.dxf"
    doc2.saveas(str(p2))
    r2 = _cli("measure", str(p2), "--layout", "Layout1", "--json")
    assert len(r2["viewports"]) == 2
    assert {vp["scale_ratio"] for vp in r2["viewports"]} == {"1:100", "1:50"}
    assert all(vp["model"]["total_gross_area"] == pytest.approx(100.0, rel=1e-6) for vp in r2["viewports"])
    assert r2["model_visible_union"]["total_gross_area"] == pytest.approx(100.0, rel=1e-6)

    # Case 3: Viewport cropping exactly half of 10x10 m room -> 50 m²
    doc3, msp3, psp3 = _make_ps_doc(model_insunits=6, paper_units_mm=True)
    msp3.add_lwpolyline([(0, 0), (10, 0), (10, 10), (0, 10)], close=True)
    # Clip window in model space: x in [-5, 5], y in [-5, 15] -> covers [0, 5] x [0, 10] = 50
    _add_vp(psp3, center=(200, 200), size=(100, 200), view_center=(0, 5), view_height=20.0)
    p3 = tmp_path / "vp_case3.dxf"
    doc3.saveas(str(p3))
    r3 = _cli("measure", str(p3), "--layout", "Layout1", "--json")
    assert r3["viewports"][0]["model"]["total_gross_area"] == pytest.approx(50.0, rel=1e-6)
    assert r3["model_visible_union"]["total_gross_area"] == pytest.approx(50.0, rel=1e-6)

    # Case 4: Off viewport (`status=0`) excluded from `viewports[]` and `model_visible_union`
    doc4, msp4, psp4 = _make_ps_doc(model_insunits=6, paper_units_mm=True)
    msp4.add_lwpolyline([(0, 0), (10, 0), (10, 10), (0, 10)], close=True)
    msp4.add_lwpolyline([(100, 0), (120, 0), (120, 10), (100, 10)], close=True)
    _add_vp(psp4, center=(200, 200), size=(200, 200), view_center=(5, 5), view_height=20.0, status=2)
    _add_vp(psp4, center=(500, 200), size=(200, 200), view_center=(110, 5), view_height=20.0, status=0)
    p4 = tmp_path / "vp_case4.dxf"
    doc4.saveas(str(p4))
    r4 = _cli("measure", str(p4), "--layout", "Layout1", "--json")
    assert len(r4["viewports"]) == 1
    assert r4["model_visible_union"]["total_gross_area"] == pytest.approx(100.0, rel=1e-6)

    # Case 5: 30° twisted viewport sees full 10x10 room -> exact 100 within <= 1e-6
    doc5, msp5, psp5 = _make_ps_doc(model_insunits=6, paper_units_mm=True)
    msp5.add_lwpolyline([(0, 0), (10, 0), (10, 10), (0, 10)], close=True)
    _add_vp(psp5, center=(200, 200), size=(300, 300), view_center=(5, 5), view_height=30.0, twist_deg=30.0)
    p5 = tmp_path / "vp_case5.dxf"
    doc5.saveas(str(p5))
    r5 = _cli("measure", str(p5), "--layout", "Layout1", "--json")
    assert r5["viewports"][0]["twist_deg"] == pytest.approx(30.0, abs=1e-6)
    assert r5["viewports"][0]["model"]["total_gross_area"] == pytest.approx(100.0, rel=1e-6)

    # Case 6: Cross-unit Inch paper + Millimeter model -> scale_ratio == "1:100"
    doc6, msp6, psp6 = _make_ps_doc(model_insunits=4, paper_units_mm=False)
    msp6.add_lwpolyline([(0, 0), (10_000, 0), (10_000, 10_000), (0, 10_000)], close=True)
    # 10 in paper = 254 mm; 1:100 means view_height = 25,400 mm => lambda = 10/25400 = 1/2540
    _add_vp(psp6, center=(10, 10), size=(10, 10), view_center=(5000, 5000), view_height=25_400.0)
    p6 = tmp_path / "vp_case6.dxf"
    doc6.saveas(str(p6))
    r6 = _cli("measure", str(p6), "--layout", "Layout1", "--json")
    assert r6["paper"]["units"] == "Inches"
    assert r6["viewports"][0]["model"]["units"] == "Millimeters"
    assert r6["viewports"][0]["scale_ratio"] == "1:100"
    assert r6["viewports"][0]["model"]["total_gross_area"] == pytest.approx(1e8, rel=1e-6)

    # Case 7: VPLAYER per-viewport frozen layers (including overlapping layers -> zero double-count!)
    doc7, msp7, psp7 = _make_ps_doc(model_insunits=6, paper_units_mm=True)
    doc7.layers.add("LAYER_A")
    doc7.layers.add("LAYER_B")
    msp7.add_lwpolyline([(0, 0), (10, 0), (10, 10), (0, 10)], close=True, dxfattribs={"layer": "LAYER_A"})
    # LAYER_B overlaps half of LAYER_A ([5..15] x [0..10], area=100; union with LAYER_A = 150)
    msp7.add_lwpolyline([(5, 0), (15, 0), (15, 10), (5, 10)], close=True, dxfattribs={"layer": "LAYER_B"})
    vp7a = _add_vp(psp7, center=(200, 200), size=(300, 300), view_center=(7.5, 5), view_height=30.0)
    vp7a.frozen_layers = ["LAYER_B"]
    vp7b = _add_vp(psp7, center=(600, 200), size=(300, 300), view_center=(7.5, 5), view_height=30.0)
    vp7b.frozen_layers = ["LAYER_A"]
    p7 = tmp_path / "vp_case7.dxf"
    doc7.saveas(str(p7))
    r7 = _cli("measure", str(p7), "--layout", "Layout1", "--json")
    assert len(r7["viewports"]) == 2
    assert r7["viewports"][0]["model"]["total_gross_area"] == pytest.approx(100.0, rel=1e-5)
    assert r7["viewports"][1]["model"]["total_gross_area"] == pytest.approx(100.0, rel=1e-5)
    # Overlapping visible union MUST be 150 (NOT 200!)
    assert r7["model_visible_union"]["total_gross_area"] == pytest.approx(150.0, rel=1e-5)

    # Case 8: Non-rectangular circular clip boundary (r=50mm paper at lambda=10 => r=5m model inside 20x20 room)
    doc8, msp8, psp8 = _make_ps_doc(model_insunits=6, paper_units_mm=True)
    msp8.add_lwpolyline([(0, 0), (20, 0), (20, 20), (0, 20)], close=True)
    clip_circ = psp8.add_circle((200, 200), radius=50.0)
    vp8 = _add_vp(psp8, center=(200, 200), size=(200, 200), view_center=(10, 10), view_height=20.0)
    vp8.dxf.clipping_boundary_handle = clip_circ.dxf.handle
    vp8.dxf.flags = int(vp8.dxf.get("flags", 0)) | 0x10000
    p8 = tmp_path / "vp_case8.dxf"
    doc8.saveas(str(p8))
    r8 = _cli("measure", str(p8), "--layout", "Layout1", "--json")
    assert r8["viewports"][0]["model"]["total_gross_area"] == pytest.approx(math.pi * 25.0, rel=1e-3)
    assert r8["paper"]["total_gross_area"] == pytest.approx(0.0, abs=1e-6)  # clip def excluded from paper!

    # Case 9b: Non-plan (3D isometric) & perspective viewports degrade paper projection honestly
    doc9, msp9, psp9 = _make_ps_doc(model_insunits=6, paper_units_mm=True)
    msp9.add_lwpolyline([(0, 0), (10, 0), (10, 10), (0, 10)], close=True)
    _add_vp(
        psp9, center=(200, 200), size=(200, 200), view_center=(5, 5), view_height=20.0,
        view_dir=(1.0, 1.0, 1.0), perspective=True,
    )
    p9 = tmp_path / "vp_case9b.dxf"
    doc9.saveas(str(p9))
    r9 = _cli("measure", str(p9), "--layout", "Layout1", "--json")
    vp9 = r9["viewports"][0]
    assert vp9["paper_projected_gross_area"] is None
    assert vp9["paper_projected_net_area"] is None
    assert "non_plan_viewport" in vp9["degraded_reasons"]
    assert "perspective_viewport" in vp9["degraded_reasons"]
    assert vp9["model"]["total_net_area"] is None
    assert r9["model_visible_union"]["total_net_area"] is None


# ---------------------------------------------------------------------------
# §3: $DWGCODEPAGE %%nnn decoding + zero C1 control characters
# ---------------------------------------------------------------------------
def test_v5_s3_percent_codepage_decoding_and_zero_c1_control_chars(tmp_path: Path) -> None:
    # Windows-1252 (default ANSI_1252) Standard font: %%131 -> 'ƒ', %%132 -> '„', %%233 -> 'é'
    d1 = ezdxf.new("R2010")
    d1.header["$DWGCODEPAGE"] = "ANSI_1252"
    d1.modelspace().add_text("A%%131B%%132C%%233", dxfattribs={"insert": (0, 0), "height": 5.0, "style": "Standard"})
    f1 = tmp_path / "cp1252.dxf"
    d1.saveas(str(f1))
    ins1 = _cli("inspect", str(f1), "--full", "--json")["inspect"]
    t1 = ins1["texts"][0]["text"]
    assert t1 == "A\u0192B\u201eC\u00e9", f"Unexpected CP1252 decode: {t1!r}"

    # ANSI_936 (GBK multi-byte): %%132 is a lead byte -> preserve literal "%%132", zero C1 chars!
    # Write ASCII DXF header directly because ezdxf overwrites $DWGCODEPAGE to ANSI_1252 on R2010 save.
    f2 = tmp_path / "cp936.dxf"
    f2.write_text(
        "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1024\n9\n$DWGCODEPAGE\n3\nANSI_936\n0\nENDSEC\n"
        "0\nSECTION\n2\nENTITIES\n"
        "0\nTEXT\n8\n0\n7\nStandard\n10\n0\n20\n0\n30\n0\n40\n5\n1\nX%%132Y\n"
        "0\nENDSEC\n0\nEOF\n",
        encoding="ascii",
    )
    ins2 = _cli("inspect", str(f2), "--full", "--json")["inspect"]
    t2 = ins2["texts"][0]["text"]
    assert t2 == "X%%132Y", f"ANSI_936 %%132 must stay literal, got: {t2!r}"
    assert ins2.get("undecodable_percent_codes", 0) >= 1

    # Global zero-C1 check across ALL 15 public DWGs
    def _has_c1(obj) -> list[str]:
        bad: list[str] = []
        if isinstance(obj, str):
            if any(0x80 <= ord(c) <= 0x9F for c in obj):
                bad.append(repr(obj[:80]))
        elif isinstance(obj, dict):
            for v in obj.values():
                bad.extend(_has_c1(v))
        elif isinstance(obj, list):
            for v in obj:
                bad.extend(_has_c1(v))
        return bad

    for dwg in sorted(PUBLIC_DIR.rglob("*.dwg")):
        ins = _cli("inspect", str(dwg), "--full", "--json")
        c1_hits = _has_c1(ins)
        assert not c1_hits, f"C1 control chars leaked in {dwg.name}: {c1_hits[:3]}"


# ---------------------------------------------------------------------------
# §4: SHX glyph-first rebar detection + narrowed fallback whitelist
# ---------------------------------------------------------------------------
def test_v5_s4_shx_glyph_first_rebar_classification(tmp_path: Path) -> None:
    shx_dir = tmp_path / "shx_fonts"
    shx_dir.mkdir()
    # Rebar glyph (circle opcode 0x0A + vertical stem) inside non-rebar filename `custom_gb.shx`
    rebar_glyph = bytes([
        0x00, 0x02, 0x08, 4, 2, 0x01, 0x0A, 3, 0x00,
        0x02, 0x08, 0, 254, 0x01, 0x08, 0, 10, 0x02, 0x08, 6, 0, 0x00,
    ])
    (shx_dir / "custom_gb.shx").write_bytes(
        _build_unifont_shx("Custom Rebar", 10, 2, [(130, rebar_glyph), (131, rebar_glyph), (132, rebar_glyph)])
    )
    # Plain short-stroke punctuation glyph inside rebar-like filename `tssd_fake.shx`
    plain_glyph = bytes([0x00, 0x01, 0x08, 1, 2, 0x02, 0x08, 3, 0, 0x00])
    (shx_dir / "tssd_fake.shx").write_bytes(
        _build_unifont_shx("Plain", 10, 2, [(130, plain_glyph), (131, plain_glyph), (132, plain_glyph)])
    )

    # 1. Disk SHX glyph geometry overrides filename (both positive and negative!)
    d1 = ezdxf.new("R2010")
    d1.styles.add("S_CUSTOM", font="custom_gb.shx")
    d1.styles.add("S_FAKE", font="tssd_fake.shx")
    d1.modelspace().add_text("C=%%13220", dxfattribs={"insert": (0, 0), "height": 5.0, "style": "S_CUSTOM"})
    d1.modelspace().add_text("F=%%13220", dxfattribs={"insert": (0, 20), "height": 5.0, "style": "S_FAKE"})
    f1 = tmp_path / "shx_glyph_first.dxf"
    d1.saveas(str(f1))
    ins1 = _cli("inspect", str(f1), "--full", "--json", env_extra={"CADPEEK_SHX_DIR": str(shx_dir)})["inspect"]
    by_prefix = {t["text"][:2]: t["text"] for t in ins1["texts"]}
    assert by_prefix["C="] == "C=Φ(Ⅲ)20", f"Glyph rebar font should decode rebar: {by_prefix}"
    assert "Φ(" not in by_prefix["F="], f"Plain glyph must override tssd* filename: {by_prefix}"
    assert ins1.get("rebar_font_inferred_by_name") is False

    # 2. Without SHX files on disk: narrowed whitelist accepts tssdeng (inferred_by_name=True)
    #    and rejects general GB font gbenor.shx.
    d2 = ezdxf.new("R2010")
    d2.styles.add("S_TSSD", font="tssdeng.shx")
    d2.styles.add("S_GB", font="gbenor.shx")
    d2.modelspace().add_text("T=%%13220", dxfattribs={"insert": (0, 0), "height": 5.0, "style": "S_TSSD"})
    d2.modelspace().add_text("G=%%13220", dxfattribs={"insert": (0, 20), "height": 5.0, "style": "S_GB"})
    f2 = tmp_path / "shx_whitelist.dxf"
    d2.saveas(str(f2))
    empty_dir = tmp_path / "no_shx"
    empty_dir.mkdir()
    ins2 = _cli("inspect", str(f2), "--full", "--json", env_extra={"CADPEEK_SHX_DIR": str(empty_dir)})["inspect"]
    by_p2 = {t["text"][:2]: t["text"] for t in ins2["texts"]}
    assert by_p2["T="] == "T=Φ(Ⅲ)20"
    assert "Φ(" not in by_p2["G="], f"General gbenor.shx must NOT map rebar: {by_p2}"
    assert ins2.get("rebar_font_inferred_by_name") is True


# ---------------------------------------------------------------------------
# §5: Non-plotting layer exclusion + sample_AC1015 circle recovery
# ---------------------------------------------------------------------------
def test_v5_s5_nonplot_layers_and_sample_ac1015_circle(tmp_path: Path) -> None:
    d = ezdxf.new("R2010")
    if "Defpoints" not in d.layers:
        d.layers.add("Defpoints")
    np_ly = d.layers.add("AUX_NOPLOT")
    np_ly.dxf.plot = 0
    msp = d.modelspace()
    msp.add_lwpolyline([(0, 0), (10, 0), (10, 10), (0, 10)], close=True, dxfattribs={"layer": "0"})
    msp.add_lwpolyline([(50, 0), (60, 0), (60, 10), (50, 10)], close=True, dxfattribs={"layer": "Defpoints"})
    msp.add_lwpolyline([(100, 0), (120, 0), (120, 10), (100, 10)], close=True, dxfattribs={"layer": "AUX_NOPLOT"})
    f = tmp_path / "nonplot_rule.dxf"
    d.saveas(str(f))

    m_def = _cli("measure", str(f), "--json")
    assert m_def["total_gross_area"] == pytest.approx(100.0, rel=1e-6)
    assert m_def["total_linear_length"] == pytest.approx(40)
    assert sum(r["total_length"] for r in m_def["by_layer"]) == pytest.approx(40)
    selected = _cli("measure", str(f), "--layer", "AUX_NOPLOT", "--json")
    assert selected["total_linear_length"] == pytest.approx(60)
    excluded_names = {row["layer"].lower() for row in m_def["excluded_nonplot_layers"]}
    assert excluded_names == {"defpoints", "aux_noplot"}

    m_inc = _cli("measure", str(f), "--include-nonplot-layers", "--json")
    assert m_inc["total_gross_area"] == pytest.approx(400.0, rel=1e-6)
    assert m_inc["total_linear_length"] == pytest.approx(140)
    assert m_inc["excluded_nonplot_layers"] == []

    # Real sample_AC1015.dwg XCLIP circle inside `my_block` recovered
    q = _cli(
        "query", str(PUBLIC_DIR / "sample_AC1015.dwg"),
        "--bbox", "47,-38,52,-33", "--type", "CIRCLE", "--json",
    )
    assert q["total"] == 1
    assert q["entities"][0]["handle_hex"] == "A0F"
    assert q["entities"][0]["area"] == pytest.approx(8.1093, rel=1e-3)


# ---------------------------------------------------------------------------
# §6 & §10: Protocol DIMPOST recall + 3 mandatory negative guardrails
# ---------------------------------------------------------------------------
def test_v5_s6_dimpost_protocol_recall_and_three_guardrails(tmp_path: Path) -> None:
    def _build_dim_dxf(
        name: str,
        *,
        insunits: int,
        side: float,
        dimlfac: float,
        dimpost: str,
        note: str | None = None,
    ) -> Path:
        doc = ezdxf.new("R2010")
        doc.header["$INSUNITS"] = insunits
        msp = doc.modelspace()
        msp.add_lwpolyline([(0, 0), (side, 0), (side, side), (0, side)], close=True)
        for idx, base_y in enumerate((-side * 0.2, -side * 0.35, -side * 0.5)):
            _add_dim_with_style(
                doc, msp, (0, 0), (side, 0), (side * 0.5, base_y),
                style_name="S_DIM", dimlfac=dimlfac, dimpost=dimpost,
            )
        if note:
            msp.add_text(note, dxfattribs={"insert": (0, side * 1.2), "height": side * 0.05})
        p = tmp_path / f"{name}.dxf"
        doc.saveas(str(p))
        return p

    # 1. cm drawing ($INSUNITS=5, 1000cm x 1000cm = 100 m²), DIMLFAC=10, NO DIMPOST -> null
    f_no_dp = _build_dim_dxf("cm_no_dimpost", insunits=5, side=1000.0, dimlfac=10.0, dimpost="<>")
    r_no_dp = _cli("measure", str(f_no_dp), "--json")
    assert r_no_dp.get("total_net_area_m2") is None
    assert r_no_dp["area_m2_unavailable_reason"] == "dimlfac_scale_or_unit_ambiguous"

    # 2. cm drawing + unit note ALONE (no DIMPOST) -> still null (note cannot decide alone!)
    f_note_only = _build_dim_dxf(
        "cm_note_only", insunits=5, side=1000.0, dimlfac=10.0, dimpost="<>", note="图中尺寸单位均以mm计"
    )
    r_note_only = _cli("measure", str(f_note_only), "--json")
    assert r_note_only.get("total_net_area_m2") is None
    assert r_note_only["area_m2_unavailable_reason"] == "dimlfac_scale_or_unit_ambiguous"

    # 3. cm drawing + DIMPOST="<>mm" -> 100.0 m², scale_source="dimpost", confidence="medium"
    f_dp = _build_dim_dxf("cm_dimpost_mm", insunits=5, side=1000.0, dimlfac=10.0, dimpost="<>mm")
    r_dp = _cli("measure", str(f_dp), "--json")
    assert r_dp["total_net_area_m2"] == pytest.approx(100.0, rel=1e-6)
    assert r_dp["scale_source"] == "dimpost"
    assert r_dp["calibrated_scale"]["confidence"] == "medium"

    # 4. cm drawing + DIMPOST="<>mm" + corroborating note -> 100.0 m², confidence="high"
    f_dp_hi = _build_dim_dxf(
        "cm_dimpost_mm_hi", insunits=5, side=1000.0, dimlfac=10.0, dimpost="<>mm", note="图中尺寸单位均以mm计"
    )
    r_dp_hi = _cli("measure", str(f_dp_hi), "--json")
    assert r_dp_hi["total_net_area_m2"] == pytest.approx(100.0, rel=1e-6)
    assert r_dp_hi["scale_source"] == "dimpost"
    assert r_dp_hi["calibrated_scale"]["confidence"] == "high"

    # 5. inch drawing ($INSUNITS=1, 120 in = 10 ft -> 9.290304 m²) + DIMLFAC=1/12 + DIMPOST="<>ft"
    f_in = _build_dim_dxf("in_dimpost_ft", insunits=1, side=120.0, dimlfac=1.0 / 12.0, dimpost="<>ft")
    r_in = _cli("measure", str(f_in), "--json")
    assert r_in["total_net_area_m2"] == pytest.approx((120.0 * 0.0254) ** 2, rel=1e-5)
    assert r_in["scale_source"] == "dimpost"

    # 6. Negative Guardrail #1: DIMPOST contradicts $INSUNITS ($INSUNITS=4 mm, DIMLFAC=10, DIMPOST="<>mm")
    f_g1 = _build_dim_dxf("guard1_conflict_ins", insunits=4, side=1000.0, dimlfac=10.0, dimpost="<>mm")
    r_g1 = _cli("measure", str(f_g1), "--json")
    assert r_g1.get("total_net_area_m2") is None
    assert r_g1["area_m2_unavailable_reason"] == "dimpost_conflicts_with_insunits"
    assert r_g1["calibrated_scale"]["confidence"] == "low"

    # 7. Negative Guardrail #2: DIMPOST prefix-only (`M<>`) with DIMLFAC=10 -> null
    f_g2 = _build_dim_dxf("guard2_prefix_only", insunits=5, side=1000.0, dimlfac=10.0, dimpost="M<>")
    r_g2 = _cli("measure", str(f_g2), "--json")
    assert r_g2.get("total_net_area_m2") is None
    assert r_g2["area_m2_unavailable_reason"] == "dimlfac_scale_or_unit_ambiguous"
    assert r_g2["calibrated_scale"]["confidence"] == "low"

    # 8. Negative Guardrail #3: Unit note contradicts DIMPOST ($INSUNITS=5, DIMLFAC=10, DIMPOST="<>mm", note="单位：m")
    f_g3 = _build_dim_dxf(
        "guard3_conflict_note", insunits=5, side=1000.0, dimlfac=10.0, dimpost="<>mm", note="图中尺寸单位均以m计"
    )
    r_g3 = _cli("measure", str(f_g3), "--json")
    assert r_g3.get("total_net_area_m2") is None
    assert r_g3["area_m2_unavailable_reason"] == "dimpost_conflicts_with_unit_note"
    assert r_g3["calibrated_scale"]["confidence"] == "low"
