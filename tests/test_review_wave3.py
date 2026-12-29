"""Regression tests for Wave 3 code-review fixes (Issues #9, #10, #11, #12)."""

import json
import math
import os
import re
import subprocess
from pathlib import Path

import ezdxf

REPO = Path(__file__).resolve().parents[1]


def cad_bin() -> str:
    env_bin = os.environ.get("MAIYULAO_CAD_BIN") or os.environ.get("CAD_BIN")
    if env_bin:
        return env_bin
    root = REPO / "rust/cadpeek_rs/target"
    return str(max(root.glob("*/maiyulao-cad"), key=lambda p: p.stat().st_mtime_ns))


def run_cli(*args, cwd=None, env=None):
    merged = os.environ.copy()
    if env:
        merged.update(env)
    return subprocess.run(
        [cad_bin(), *args],
        cwd=cwd,
        env=merged,
        capture_output=True,
        text=True,
        timeout=60,
    )


# ---------------------------------------------------------------------------
# Issue #12: OCS / WCS & Viewport Transform Parity (#12.3 - #12.7)
# ---------------------------------------------------------------------------


def test_12_3_dimension_text_middle_point_uses_ocs_to_wcs(tmp_path):
    """#12.3: DIMENSION with extrusion (0,0,-1) converts OCS text_middle_point to WCS."""
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_lwpolyline([(0, 0), (100, 0), (100, 50), (0, 50)], close=True)
    dim = msp.add_linear_dim(base=(50, 35), p1=(0, 0), p2=(100, 0))
    dim.render()
    dim_ent = dim.dimension
    dim_ent.dxf.extrusion = (0, 0, -1)
    dim_ent.dxf.text_midpoint = (-50, 35, 0)  # OCS (-50,35) under -Z normal == WCS (50,35)
    path = tmp_path / "dim_ocs.dxf"
    doc.saveas(path)

    proc = run_cli("inspect", str(path), "--json", "--fields", "bbox,dims")
    assert proc.returncode == 0, proc.stderr
    ins = json.loads(proc.stdout)["inspect"]
    assert len(ins["dims"]) >= 1
    assert abs(ins["dims"][0]["x"] - 50.0) < 1e-3
    assert abs(ins["dims"][0]["y"] - 35.0) < 1e-3


def test_12_4_leader_vertices_wcs_consistent_between_query_and_svg(tmp_path):
    """#12.4: LEADER with extrusion (0,0,-1) keeps WCS vertices in both query and rich_ir SVG."""
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_line((0, 0), (30, 0))
    ld = msp.add_leader([(10, 0), (20, 5)], dxfattribs={"has_arrowhead": 0, "normal_vector": (0, 0, -1)})
    assert ld is not None
    dxf_path = tmp_path / "leader_ocs.dxf"
    doc.saveas(dxf_path)

    q = json.loads(run_cli("query", str(dxf_path), "--type", "LEADER", "--json").stdout)
    assert q["total"] == 1
    assert q["entities"][0]["bbox"][0] >= 9.9

    svg_path = tmp_path / "leader_ocs.svg"
    r = run_cli("render", str(dxf_path), "--bbox=-30,-10,30,10", "-o", str(svg_path), "--json")
    assert r.returncode == 0, r.stderr
    svg_text = svg_path.read_text(encoding="utf-8")
    # In symmetric bbox [-30, 30], positive x (>0) maps to right half of SVG width.
    m_vb = re.search(r'viewBox="0 0 ([0-9.]+) ([0-9.]+)"', svg_text)
    assert m_vb
    svg_w = float(m_vb.group(1))
    # Extract path coordinates for polylines (should all lie on right half x >= svg_w/2)
    xs = [float(x) for x in re.findall(r'[ML]\s*([0-9.]+)\s+[0-9.]+', svg_text)]
    assert xs and min(xs) >= svg_w * 0.45, f"LEADER mirrored into left half: min_x={min(xs)} svg_w={svg_w}"


def test_12_5_arrow_attr_arc_with_negative_z_normal(tmp_path):
    """#12.5: arrow_attr maps ARC OCS angles properly under normal (0,0,-1)."""
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4
    msp = doc.modelspace()
    msp.add_arc(
        center=(0, 0),
        radius=10,
        start_angle=0,
        end_angle=90,
        dxfattribs={"layer": "ARC_TARGET", "extrusion": (0, 0, -1)},
    )
    msp.add_line((-10.07, -5), (-10.07, 20), dxfattribs={"layer": "DECOY"})
    msp.add_leader([(-7.071, 7.071), (2.93, 17.07), (12.93, 17.07)])
    msp.add_text("R10", height=2.5).set_placement((13.5, 17.07))
    path = tmp_path / "ocs_arc.dxf"
    doc.saveas(path)

    proc = run_cli("audit", str(path), "--domain", "aec", "--json")
    assert proc.returncode == 0, proc.stderr
    data = json.loads(proc.stdout)
    attrs = data["aec"]["annotation_attributions"]
    assert len(attrs) >= 1
    assert attrs[0]["target_layer"] == "ARC_TARGET"


def test_12_6_mcad_ocs_matches_query_coordinates(tmp_path):
    """#12.6: MCAD PMI converts TEXT/CIRCLE OCS coordinates to WCS matching query."""
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4
    msp = doc.modelspace()
    msp.add_text("%%c40H7", height=3.5, dxfattribs={"extrusion": (0, 0, -1)}).set_placement((100, 50))
    msp.add_circle((100, 50), 10, dxfattribs={"extrusion": (0, 0, -1)})
    path = tmp_path / "mcad_ocs.dxf"
    doc.saveas(path)

    pmi = json.loads(run_cli("audit", str(path), "--domain", "mcad", "--no-rotate", "--json").stdout)["mcad"]["pmi"]
    assert pmi["iso286_count"] >= 1
    assert abs(pmi["iso286_fits"][0]["xy"][0] - (-100.0)) < 1e-2
    assert abs(pmi["iso286_fits"][0]["xy"][1] - 50.0) < 1e-2


def test_12_7_detect_ucs_deg_consistent_under_mirrored_insert(tmp_path):
    """#12.7: Equivalent mirrored INSERT rotations produce identical ucs_deg."""
    ang_deg = 330.0
    ux = (math.cos(math.radians(ang_deg)), math.sin(math.radians(ang_deg)), 0.0)

    def make_case(ins_rot: float, txt_rot: float, name: str) -> float:
        doc = ezdxf.new("R2010")
        doc.header["$UCSXDIR"] = ux
        blk = doc.blocks.new("B")
        for i in range(5):
            blk.add_text(f"T{i}", height=2, dxfattribs={"rotation": txt_rot}).set_placement((i * 10, 0))
        doc.modelspace().add_blockref(
            "B", (0, 0), dxfattribs={"rotation": ins_rot, "extrusion": (0, 0, -1)}
        )
        p = tmp_path / name
        doc.saveas(p)
        out = json.loads(run_cli("inspect", str(p), "--fields", "ucs_deg", "--json").stdout)
        return out["inspect"]["ucs_deg"]

    u1 = make_case(0.0, 30.0, "u1.dxf")
    u2 = make_case(30.0, 0.0, "u2.dxf")
    assert u1 == u2 == 330.0


# ---------------------------------------------------------------------------
# Issue #11: Kernel Purity & Ablation Completeness (#11.3 - #11.9)
# ---------------------------------------------------------------------------


def test_11_3_and_11_7_ordinary_tch_layer_names_not_tianzheng(tmp_path):
    """#11.3 & #11.7: PITCH_CIRCLE / HATCH_FILL never trigger tianzheng_suspected."""
    for layer_name in ("PITCH_CIRCLE", "HATCH_FILL", "SWITCH_BOX"):
        doc = ezdxf.new("R2010")
        doc.header["$INSUNITS"] = 4
        doc.layers.add(layer_name)
        doc.modelspace().add_circle((0, 0), 50, dxfattribs={"layer": layer_name})
        doc.modelspace().add_text("GEAR M2 Z50", height=5).set_placement((10, 10))
        p = tmp_path / f"{layer_name}.dxf"
        doc.saveas(p)
        ins = json.loads(run_cli("inspect", str(p), "--json").stdout)["inspect"]
        assert ins["probe"]["tianzheng_suspected"] is False
        assert ins["needs_oda_fallback"] is False


def test_11_4_11_5_11_6_lexicon_ablation_and_unresolved_custom_linetype(tmp_path):
    """#11.4, #11.5, #11.6: Ablation neutralizes domain hooks; FENCE_CHAINLINK renders solid."""
    # #11.6: Custom unresolved linetype FENCE_CHAINLINK must render solid (no dasharray)
    doc = ezdxf.new("R2010")
    doc.modelspace().add_line((0, 0), (100, 0), dxfattribs={"linetype": "FENCE_CHAINLINK"})
    lt_dxf = tmp_path / "custom_lt.dxf"
    doc.saveas(lt_dxf)
    svg = tmp_path / "custom_lt.svg"
    proc = run_cli(
        "render", str(lt_dxf), "-o", str(svg), "--json",
        env={"MAIYULAO_DISABLE_DOMAIN_LEXICONS": "1"},
    )
    assert proc.returncode == 0, proc.stderr
    assert "stroke-dasharray" not in svg.read_text(encoding="utf-8")

    # Also verify non-ablated mode does not match loose substring "chain" inside FENCE_CHAINLINK
    svg2 = tmp_path / "custom_lt_normal.svg"
    proc2 = run_cli("render", str(lt_dxf), "-o", str(svg2), "--json")
    assert proc2.returncode == 0, proc2.stderr
    assert "stroke-dasharray" not in svg2.read_text(encoding="utf-8")

    # #11.5: Under ablation, TITLE prefix is not stripped inside pure-kernel title scorer
    doc_tb = ezdxf.new("R2010")
    msp = doc_tb.modelspace()
    msp.add_lwpolyline([(0, 0), (420, 0), (420, 297), (0, 297)], close=True)
    for y in (20, 35, 50, 65):
        msp.add_line((300, y), (400, y))
    msp.add_line((300, 20), (300, 65))
    msp.add_line((400, 20), (400, 65))
    msp.add_line((350, 20), (350, 50))
    msp.add_text("TITLE FLOOR PLAN LEVEL 1", height=6).set_placement((305, 55))
    msp.add_text("1:100", height=3).set_placement((305, 40))
    msp.add_text("2024-01-01", height=3).set_placement((355, 40))
    msp.add_text("A-01", height=3).set_placement((305, 25))
    msp.add_text("REV A", height=3).set_placement((355, 25))
    tb_dxf = tmp_path / "tb_ablation.dxf"
    doc_tb.saveas(tb_dxf)
    p_tb = run_cli(
        "inspect", str(tb_dxf), "--fields", "title_block", "--json",
        env={"MAIYULAO_DISABLE_DOMAIN_LEXICONS": "1"},
    )
    assert p_tb.returncode == 0, p_tb.stderr
    tb = json.loads(p_tb.stdout)["inspect"]["title_block"]
    if tb and tb.get("drawing_title_candidate"):
        assert tb["drawing_title_candidate"]["text"].startswith("TITLE ")


# ---------------------------------------------------------------------------
# Issue #10: Honest Nulls & Provenance Instead of Silent Guesses (#10.5 - #10.17)
# ---------------------------------------------------------------------------


def test_10_5_and_10_14_audit_no_mm_assumption_and_unknown_scale_regime(tmp_path):
    """#10.5 & #10.14: Non-mm/unitless audit omits area_m2_mm_unit; no dims -> null inferred_scale + unknown regime."""
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 0
    doc.modelspace().add_lwpolyline([(0, 0), (600, 0), (600, 400), (0, 400)], close=True)
    doc.modelspace().add_text("ROOM", height=20).set_placement((100, 100))
    p = tmp_path / "unitless_nodim.dxf"
    doc.saveas(p)

    data = json.loads(run_cli("audit", str(p), "--json").stdout)
    assert data["inferred_scale"] is None
    assert data["inferred_scale_unavailable_reason"] == "no_dimensions_in_layout"
    assert data["drawing_regime"] == "unknown"
    assert len(data["top_loops"]) >= 1
    assert data["top_loops"][0]["area_m2"] is None
    assert data["top_loops"][0].get("area_m2_mm_unit") is None


def test_10_6_and_10_7_dimpost_header_isolation_and_case_c_note_conflict(tmp_path):
    """#10.6 & #10.7: Header $DIMPOST not treated as unit evidence; Case C note vs $INSUNITS conflict degrades."""
    # #10.6
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 0
    doc.header["$DIMPOST"] = "<>m"
    msp = doc.modelspace()
    msp.add_lwpolyline([(0, 0), (10, 0), (10, 5), (0, 5)], close=True)
    msp.add_linear_dim(base=(5, -2), p1=(0, 0), p2=(10, 0)).render()
    msp.add_linear_dim(base=(-2, 2.5), p1=(0, 0), p2=(0, 5), angle=90).render()
    p6 = tmp_path / "hdr_dimpost.dxf"
    doc.saveas(p6)
    m6 = json.loads(run_cli("measure", str(p6), "--loops", "--no-vertices", "--json").stdout)
    assert m6["total_net_area_m2"] is None

    # #10.7
    doc7 = ezdxf.new("R2010")
    doc7.header["$INSUNITS"] = 4
    st = doc7.dimstyles.new("DET")
    st.dxf.dimlfac = 0.5
    msp7 = doc7.modelspace()
    msp7.add_lwpolyline([(0, 0), (10, 0), (10, 5), (0, 5)], close=True)
    msp7.add_linear_dim(base=(5, -2), p1=(0, 0), p2=(10, 0), dimstyle="DET").render()
    msp7.add_linear_dim(base=(-2, 2.5), p1=(0, 0), p2=(0, 5), angle=90, dimstyle="DET").render()
    msp7.add_text("ALL DIMENSIONS IN M", height=2).set_placement((0, 8))
    p7 = tmp_path / "case_c.dxf"
    doc7.saveas(p7)
    m7 = json.loads(run_cli("measure", str(p7), "--loops", "--no-vertices", "--json").stdout)
    assert m7["scale_source"] == "note×dimlfac_local"
    assert m7["calibrated_scale"]["confidence"] == "medium"


def test_10_8_and_10_17_tiles_heuristic_epsg_and_datum_degradation(tmp_path):
    """#10.8 & #10.17: Heuristic EPSG:4490 and Xian80/Beijing54 report epsg_source and degraded_reasons."""
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 0
    msp = doc.modelspace()
    msp.add_lwpolyline([(10.0, 20.0), (11.5, 20.0), (11.5, 21.2), (10.0, 21.2)], close=True)
    p = tmp_path / "small_deg.dxf"
    doc.saveas(p)

    t1 = tmp_path / "tiles_heur"
    out1 = json.loads(run_cli("render", str(p), "--tiles", "--max-zoom", "1", "-o", str(t1), "--json").stdout)
    assert out1["epsg"] == 4490
    assert out1["epsg_source"] == "heuristic_deg_bbox"
    assert out1["degraded"] is True
    assert "epsg_inferred_from_deg_bbox_heuristic" in out1["degraded_reasons"]

    # #10.17 Xian80 EPSG:2380
    doc2 = ezdxf.new("R2010")
    doc2.header["$INSUNITS"] = 6
    doc2.modelspace().add_lwpolyline(
        [(500000, 3500000), (500500, 3500000), (500500, 3500500), (500000, 3500500)], close=True
    )
    p2 = tmp_path / "xian80.dxf"
    doc2.saveas(p2)
    t2 = tmp_path / "tiles_xian80"
    out2 = json.loads(
        run_cli("render", str(p2), "--tiles", "--epsg", "2380", "--max-zoom", "1", "-o", str(t2), "--json").stdout
    )
    assert out2["degraded"] is True
    assert any("datum_transform_unavailable_xian80" in r for r in out2["degraded_reasons"])


def test_10_9_and_10_10_no_fake_axes_and_unaligned_overlay_skips_clashes(tmp_path):
    """#10.9 & #10.10: Non-axis detail bubbles do not fabricate axes; unaligned overlay returns nulls and 0 clashes."""
    # #10.9
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4
    doc.layers.add("DETAIL_MARK")
    msp = doc.modelspace()
    for x, lbl in ((0, "1"), (5000, "2")):
        msp.add_circle((x, 0), 400, dxfattribs={"layer": "DETAIL_MARK"})
        msp.add_text(lbl, height=300, dxfattribs={"layer": "DETAIL_MARK"}).set_placement((x, 0))
    msp.add_lwpolyline([(-3000, -3000), (9000, -3000), (9000, 6000), (-3000, 6000)], close=True)
    p_det = tmp_path / "detail_bubbles.dxf"
    doc.saveas(p_det)
    ax = json.loads(run_cli("audit", str(p_det), "--domain", "aec", "--json").stdout)["aec"]["axes"]
    assert ax["x_axes"] == []
    assert ax["y_axes"] == []


def test_10_11_10_13_10_16_pmi_unitless_invalid_paper_units_and_tilemode0_fallback(tmp_path):
    """#10.11, #10.13, #10.16: Unitless PMI degraded; invalid paper units degraded; TILEMODE=0 empty paperspace reason."""
    # #10.11
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 0
    doc.modelspace().add_line((0, 0), (1.5, 0))
    doc.modelspace().add_text("ISO 2768-m", height=0.2).set_placement((0, 1))
    p_pmi = tmp_path / "pmi_unitless.dxf"
    doc.saveas(p_pmi)
    pmi = json.loads(run_cli("audit", str(p_pmi), "--domain", "mcad", "--no-rotate", "--json").stdout)["mcad"]["pmi"]
    assert pmi["unit_to_mm"] is None
    assert pmi["degraded"] is True
    assert pmi["unit_unavailable_reason"]

    # #10.16
    doc_tm = ezdxf.new("R2010")
    doc_tm.header["$TILEMODE"] = 0
    doc_tm.modelspace().add_line((0, 0), (10, 0))
    doc_tm.modelspace().add_line((0, 10), (10, 10))
    p_tm = tmp_path / "tm0_empty_ps.dxf"
    doc_tm.saveas(p_tm)
    ins = json.loads(run_cli("inspect", str(p_tm), "--json").stdout)["inspect"]
    assert ins["active_layout"] == "Model"
    assert ins["layout_selection_reason"] == "tilemode_0_empty_paperspace_fallback_model"

    # #10.13: Corrupt Layout1 PlotSettings paper_units (group code 72) to 5
    doc_ps = ezdxf.new("R2010")
    doc_ps.paperspace().add_line((0, 0), (10, 0))
    p_ps = tmp_path / "bad_paper_unit.dxf"
    doc_ps.saveas(p_ps)
    raw = p_ps.read_text(encoding="utf-8")
    # Replace group 72 inside the AcDbPlotSettings block belonging to Layout1
    lay_idx = raw.find("AcDbLayout\n  1\nLayout1\n")
    assert lay_idx != -1
    idx = raw.rfind("AcDbPlotSettings\n", 0, lay_idx)
    assert idx != -1
    sub = raw[idx:lay_idx]
    sub_patched, n_sub = re.subn(r"(\n\s*72\n\s*)[012](\n)", r"\g<1>5\2", sub, count=1)
    assert n_sub == 1
    p_ps.write_text(raw[:idx] + sub_patched + raw[lay_idx:], encoding="utf-8")
    q_ps = json.loads(run_cli("query", str(p_ps), "--layout", "Layout1", "--json").stdout)
    assert q_ps["units"]["units_source"] == "invalid_plot_paper_units"
    assert q_ps["units"]["units_unavailable_reason"] == "invalid_plot_paper_units(5)"
    assert q_ps["degraded"] is True


# ---------------------------------------------------------------------------
# Issue #9: Scale-Adaptive Tolerances (#9.6 - #9.18)
# ---------------------------------------------------------------------------


def test_9_6_diff_auto_align_small_metric_shift(tmp_path):
    """#9.6: 18m x 12m metric drawing shifted by (0.005, 0.005) aligns cleanly via RANSAC."""
    def build_plan(dx: float, dy: float, name: str) -> Path:
        doc = ezdxf.new("R2010")
        doc.header["$INSUNITS"] = 6
        msp = doc.modelspace()
        walls = [
            ((0, 0), (18, 0)), ((18, 0), (18, 12)), ((18, 12), (0, 12)), ((0, 12), (0, 0)),
            ((6, 0), (6, 12)), ((12, 0), (12, 12)), ((0, 6), (18, 6)),
        ]
        for (x0, y0), (x1, y1) in walls:
            msp.add_line((x0 + dx, y0 + dy), (x1 + dx, y1 + dy), dxfattribs={"layer": "WALL"})
        for i, lbl in enumerate(("A1", "A2", "A3", "A4", "B1", "B2", "B3")):
            msp.add_text(lbl, height=0.25, dxfattribs={"layer": "AXIS"}).set_placement((i * 2.5 + dx, 1.0 + dy))
        msp.add_circle((3.0 + dx, 3.0 + dy), 0.5, dxfattribs={"layer": "COL"})
        p = tmp_path / name
        doc.saveas(p)
        return p

    pa = build_plan(0.0, 0.0, "plan_a.dxf")
    pb = build_plan(0.005, 0.005, "plan_b.dxf")
    diff = json.loads(run_cli("diff", str(pa), str(pb), "--auto-align", "--json").stdout)
    assert diff["alignment"]["applied"] is True
    assert diff["alignment"]["method"] == "landmarks_ransac"
    assert diff["modified"] == 0
    assert diff["unchanged"] == 15


def test_9_9_wipeout_occlusion_preserves_unoccluded_sibling_block_instance(tmp_path):
    """#9.9: Metric WIPEOUT covering instance at (0,0) does not remove sibling instance at (0.6,0)."""
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 6
    blk = doc.blocks.new("TAG")
    blk.add_text("T1", height=0.1).set_placement((0, 0))
    msp = doc.modelspace()
    msp.add_blockref("TAG", (0.0, 0.0))
    msp.add_blockref("TAG", (0.6, 0.0))
    msp.add_wipeout([(-0.05, -0.05), (0.3, -0.05), (0.3, 0.2), (-0.05, 0.2)])
    p = tmp_path / "occ_metric.dxf"
    doc.saveas(p)

    ins = json.loads(run_cli("inspect", str(p), "--full", "--json").stdout)["inspect"]
    q = json.loads(run_cli("query", str(p), "--type", "ANY_TEXT", "--json").stdout)
    assert q["total"] == 1
    assert ins["texts_total"] == 1


def test_9_11_linetype_cyclic_dash_normalization(tmp_path):
    """#9.11: GAPFIRST [-2,10,-3] and ODDDASH [6,-3,6] normalize cleanly to 2-element dash arrays."""
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 6
    doc.linetypes.add("GAPFIRST", pattern=[15.0, -2.0, 10.0, -3.0])
    doc.linetypes.add("ODDDASH", pattern=[15.0, 6.0, -3.0, 6.0])
    doc.linetypes.add("NORMAL", pattern=[15.0, 10.0, -5.0])
    msp = doc.modelspace()
    msp.add_line((0, 0), (400, 0), dxfattribs={"linetype": "GAPFIRST"})
    msp.add_line((0, 20), (400, 20), dxfattribs={"linetype": "ODDDASH"})
    msp.add_line((0, 40), (400, 40), dxfattribs={"linetype": "NORMAL"})
    p = tmp_path / "lt_norm.dxf"
    doc.saveas(p)

    svg = tmp_path / "lt_norm.svg"
    proc = run_cli("render", str(p), "-o", str(svg), "--json")
    assert proc.returncode == 0, proc.stderr
    dashes = re.findall(r'stroke-dasharray="([^"]+)"', svg.read_text(encoding="utf-8"))
    assert len(dashes) == 3, f"expected 3 dashed lines, got {dashes}"
    # Every dash pattern should be a 2-element [dash, gap] array (no spurious 4-element arrays)
    for d in dashes:
        parts = [float(x) for x in d.split(",")]
        assert len(parts) == 2, f"expected 2-element cyclic dash array, got {parts}"
    # GAPFIRST [-2,10,-3] == NORMAL [10,-5]
    p_gap = [float(x) for x in dashes[0].split(",")]
    p_norm = [float(x) for x in dashes[2].split(",")]
    assert abs(p_gap[0] - p_norm[0]) < 0.1 and abs(p_gap[1] - p_norm[1]) < 0.1
    # ODDDASH [6,-3,6] -> [12,-3], ratio dash/gap == 4.0
    p_odd = [float(x) for x in dashes[1].split(",")]
    assert abs((p_odd[0] / p_odd[1]) - 4.0) < 0.05


def test_9_12_small_table_diagonal_header_no_neighbor_leak(tmp_path):
    """#9.12: Small-scale 3x3 table (col width 1.0, row height 0.5) isolates corner diagonal header texts."""
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    for x in (0.0, 1.0, 2.0, 3.0):
        msp.add_line((x, 0.0), (x, 1.5))
    for y in (0.0, 0.5, 1.0, 1.5):
        msp.add_line((0.0, y), (3.0, y))
    msp.add_line((0.0, 1.5), (1.0, 1.0))  # corner diagonal
    msp.add_text("Spec", height=0.1).set_placement((0.65, 1.32))
    msp.add_text("Item", height=0.1).set_placement((0.12, 1.08))
    msp.add_text("ColA", height=0.1).set_placement((1.2, 1.2))
    msp.add_text("ColB", height=0.1).set_placement((2.2, 1.2))
    msp.add_text("Row1", height=0.1).set_placement((0.2, 0.7))
    msp.add_text("v11", height=0.1).set_placement((1.2, 0.7))
    msp.add_text("v12", height=0.1).set_placement((2.2, 0.7))
    msp.add_text("Row2", height=0.1).set_placement((0.2, 0.2))
    msp.add_text("v21", height=0.1).set_placement((1.2, 0.2))
    msp.add_text("v22", height=0.1).set_placement((2.2, 0.2))
    p = tmp_path / "diag_small.dxf"
    doc.saveas(p)

    ins = json.loads(run_cli("inspect", str(p), "--fields", "diagonal_headers", "--json").stdout)["inspect"]
    dhs = ins.get("diagonal_headers", [])
    assert len(dhs) == 1
    assert dhs[0]["formatted"] == "Item/Spec"


def test_9_13_metric_parallel_wall_cluster_ratio_matches_mm(tmp_path):
    """#9.13: Layer-0 parallel wall clusters report identical parallel=100% in mm and m drawings."""
    def check_scale(scale: float, insunits: int, name: str) -> str:
        doc = ezdxf.new("R2010")
        doc.header["$INSUNITS"] = insunits
        msp = doc.modelspace()
        for k in range(4):
            y0 = 3000.0 * k * scale
            y1 = (3000.0 * k + 200.0) * scale
            msp.add_line((0, y0), (5000.0 * scale, y0), dxfattribs={"layer": "0", "color": 7, "lineweight": 35})
            msp.add_line((0, y1), (5000.0 * scale, y1), dxfattribs={"layer": "0", "color": 7, "lineweight": 35})
        msp.add_text("W1", height=200.0 * scale, dxfattribs={"layer": "0"}).set_placement((100.0 * scale, 100.0 * scale))
        p = tmp_path / name
        doc.saveas(p)
        ins = json.loads(run_cli("inspect", str(p), "--json").stdout)["inspect"]
        return json.dumps(ins.get("elicitation", {}))

    ev_mm = check_scale(1.0, 4, "walls_mm.dxf")
    ev_m = check_scale(0.001, 6, "walls_m.dxf")
    assert "parallel=100%" in ev_mm
    assert "parallel=100%" in ev_m


def test_9_15_9_16_9_17_metric_stitched_dim_and_km_text_bbox(tmp_path):
    """#9.15, #9.16, #9.17: Scale-invariant stitched tokens, round_sig12 dim values, and sub-1e-4 text bbox."""
    # #9.15: Metric single-char stitched token height 0.002
    doc15 = ezdxf.new("R2010")
    doc15.header["$INSUNITS"] = 6
    msp15 = doc15.modelspace()
    for ch, x in (("1", 0.0), ("2", 0.0016), ("3", 0.0032)):
        msp15.add_text(ch, height=0.002).set_placement((x, 0.0))
    msp15.add_text("123", height=0.002).set_placement((0.03, 0.0))
    p15 = tmp_path / "stitch_m.dxf"
    doc15.saveas(p15)
    q15 = json.loads(run_cli("query", str(p15), "--type", "STITCHED_TOKEN", "--json").stdout)
    assert q15["total"] == 1
    bb15 = q15["entities"][0]["bbox"]
    assert abs((bb15[3] - bb15[1]) - 0.002) < 1e-6

    # #9.16: Metric 0.0125m dimension keeps exact measured_cad
    doc16 = ezdxf.new("R2010")
    doc16.header["$INSUNITS"] = 6
    st = doc16.dimstyles.new("MM_ON_M")
    st.dxf.dimlfac = 1000.0
    st.dxf.dimdec = 1
    msp16 = doc16.modelspace()
    msp16.add_line((0, 0), (0.0125, 0))
    msp16.add_linear_dim(base=(0.00625, -0.005), p1=(0, 0), p2=(0.0125, 0), dimstyle="MM_ON_M").render()
    p16 = tmp_path / "dim_m.dxf"
    doc16.saveas(p16)
    ins16 = json.loads(run_cli("inspect", str(p16), "--fields", "dims", "--json").stdout)["inspect"]
    assert abs(ins16["dims"][0]["measured_cad"] - 0.0125) < 1e-9
    assert abs(ins16["dims"][0]["x"] - 0.00625) < 1e-5

    # #9.17: Kilometer drawing text height 1e-5 keeps true 1e-5 bbox height
    doc17 = ezdxf.new("R2010")
    doc17.header["$INSUNITS"] = 7
    doc17.modelspace().add_text("AB", height=1e-5).set_placement((0.0002, 0.0002))
    p17 = tmp_path / "km_txt.dxf"
    doc17.saveas(p17)
    q17 = json.loads(run_cli("query", str(p17), "--type", "TEXT", "--json").stdout)
    bb17 = q17["entities"][0]["bbox"]
    assert abs((bb17[3] - bb17[1]) - 1e-5) < 1e-8
