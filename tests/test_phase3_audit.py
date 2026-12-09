# -*- coding: utf-8 -*-
"""TDD tests for Phase 3 Lightweight Audit Topology Engine (cadpeek.audit)."""

from __future__ import annotations

import math

import pytest

ezdxf = pytest.importorskip("ezdxf")
from ezdxf.math import Matrix44, Vec2
from ezdxf.render import mleader

from cadpeek.core import extract_content
from cadpeek.geometry import get_layer_states
from cadpeek.audit import (
    audit_cad,
    audit_dimensions,
    build_semantic_graph,
    extract_closed_loops_and_cross_check,
)


def _new_doc():
    doc = ezdxf.new("R2010")
    return doc, doc.modelspace()


def test_audit_dimensions_override_scaled_angular_and_parsing():
    doc, msp = _new_doc()
    doc.layers.add("HIDDEN_DIM")
    doc.layers.get("HIDDEN_DIM").off()

    # 1:100 scaled dims (40 CAD units -> shown 4000 via dimlfac=100)
    ds = doc.dimstyles.add("SCALE100", dxfattribs={"dimlfac": 100.0})
    for idx, length in enumerate((40.0, 30.0, 50.0, 60.0)):
        d = msp.add_linear_dim(base=(0, 10 + idx * 5), p1=(0, 0), p2=(length, 0), dimstyle="SCALE100")
        d.render()

    # Secondary detail scale cluster (>= 3 dims at 1:50 -> 20 CAD units -> shown 1000)
    ds50 = doc.dimstyles.add("SCALE50", dxfattribs={"dimlfac": 50.0})
    for idx, length in enumerate((20.0, 24.0, 30.0)):
        d = msp.add_linear_dim(base=(200, 10 + idx * 5), p1=(200, 0), p2=(200 + length, 0), dimstyle="SCALE50")
        d.render()

    # Manual override "5000" on a 40 CAD unit line (in 1:100 drawing expected is 4000, overridden to 5000 -> +25%)
    d_bad = msp.add_linear_dim(
        base=(0, 50), p1=(0, 0), p2=(40.0, 0), dimstyle="SCALE100",
        text="5000",
    )
    d_bad.render()

    # Angular 30 deg dim (2-line) & 90 deg dim (3-point) must NOT be false-flagged
    d_ang = msp.add_angular_dim_2l(
        base=(100, 10),
        line1=((100, 0), (120, 0)),
        line2=((100, 0), (120, 20 * math.tan(math.radians(30)))),
    )
    d_ang.render()
    d_ang3 = msp.add_angular_dim_3p(base=(100, 25), center=(100, 0), p1=(120, 0), p2=(100, 20))
    d_ang3.render()

    # Non-numeric & formatted valid overrides matching measurement (or ignored annotations)
    for txt in ("NTS", "示意", "见表"):
        d_txt = msp.add_linear_dim(base=(0, 70), p1=(0, 0), p2=(40.0, 0), dimstyle="SCALE100", text=txt)
        d_txt.render()

    # Valid formatted overrides that match expected 1:100 measurement (should NOT be flagged)
    for txt, cad_len in (("L=3200", 32.0), ("%%c50", 0.5), ("(4500)", 45.0), ("50±2", 0.5), ("4×200=800", 8.0)):
        d_fmt = msp.add_linear_dim(base=(0, 90), p1=(0, 0), p2=(cad_len, 0), dimstyle="SCALE100", text=txt)
        d_fmt.render()

    # Hidden layer bad dim should be skipped
    d_hid = msp.add_linear_dim(
        base=(0, 110), p1=(0, 0), p2=(40.0, 0), dimstyle="SCALE100",
        text="9999", dxfattribs={"layer": "HIDDEN_DIM"},
    )
    d_hid.render()

    layer_states = get_layer_states(doc)
    res = audit_dimensions(doc, msp, layer_states)

    assert res["inferred_scale"] == pytest.approx(100.0, rel=1e-3)
    assert any(c["scale"] == pytest.approx(50.0, rel=1e-3) and c["count"] >= 3 for c in res["scale_clusters"])
    assert res["suspect_count"] == 1
    suspect = res["suspects"][0]
    assert suspect["severity"] == "high"
    assert suspect["is_manual_override"] is True
    assert suspect["shown_val"] == pytest.approx(5000.0)
    assert suspect["deviation_pct"] == pytest.approx(25.0, abs=0.5)


def test_audit_dimensions_nested_insert_and_medium_non_override():
    doc, msp = _new_doc()
    # Depth 2 nested block with a manual override dim
    inner = doc.blocks.new("INNER_BLK")
    d_in = inner.add_linear_dim(base=(0, 10), p1=(0, 0), p2=(100, 0), text="200")
    d_in.render()

    outer = doc.blocks.new("OUTER_BLK")
    outer.add_blockref("INNER_BLK", (0, 0))
    msp.add_blockref("OUTER_BLK", (0, 0))

    # Normal 1:1 dims to anchor scale=1.0
    for i in range(3):
        d_ok = msp.add_linear_dim(base=(0, 20 + i * 5), p1=(0, 0), p2=(100, 0))
        d_ok.render()

    # Stale geometry block text without override flag -> medium severity (>15% off)
    d_stale = msp.add_linear_dim(base=(0, 50), p1=(0, 0), p2=(100, 0))
    d_stale.render()
    geom_blk = doc.blocks.get(d_stale.dimension.dxf.geometry)
    for be in geom_blk:
        if be.dxftype() in ("MTEXT", "TEXT"):
            if be.dxftype() == "MTEXT":
                be.text = "150"
            else:
                be.dxf.text = "150"

    layer_states = get_layer_states(doc)
    res = audit_dimensions(doc, msp, layer_states)

    assert res["inferred_scale"] == pytest.approx(1.0)
    severities = {s["severity"] for s in res["suspects"]}
    assert "high" in severities
    assert "medium" in severities
    assert res["suspect_count"] == 2


def test_build_semantic_graph_binds_leader_and_multileader_to_targets():
    pytest.importorskip("shapely")
    pytest.importorskip("networkx")
    doc, msp = _new_doc()
    doc.layers.add("EQUIP")

    # Target 1: CIRCLE representing pump
    c1 = msp.add_circle((100, 100), radius=8.0, dxfattribs={"layer": "EQUIP"})
    # Target 2: INSERT block representing valve/pump
    blk = doc.blocks.new("PUMP_SYM")
    blk.add_circle((0, 0), radius=6.0)
    ins = msp.add_blockref("PUMP_SYM", (300, 100), dxfattribs={"layer": "EQUIP"})

    # Distractor circle far away
    msp.add_circle((800, 800), radius=5.0, dxfattribs={"layer": "EQUIP"})

    # Classic LEADER pointing at c1 rim, with TEXT near tail
    msp.add_leader([(108, 100), (140, 130), (170, 130)])
    msp.add_text("1#离心泵", dxfattribs={"insert": (172, 130), "height": 3.5})

    # MULTILEADER pointing at ins
    ml = msp.add_multileader_mtext("Standard")
    ml.set_content("2#循环泵")
    ml.add_leader_line(mleader.ConnectionSide.left, [Vec2(304, 100), Vec2(340, 130)])
    ml.build(insert=Vec2(345, 130))

    layer_states = get_layer_states(doc)
    content = extract_content(doc, msp, layer_states)
    res = build_semantic_graph(doc, msp, layer_states, content["texts"])

    stats = res["graph_stats"]
    assert stats["nodes"] >= 4
    assert stats["edges"] >= 2
    assert stats["connected_components"] >= 2

    bindings = res["leader_bindings"]
    assert len(bindings) == 2

    by_text = {b["text"]: b for b in bindings}
    assert "1#离心泵" in by_text
    assert by_text["1#离心泵"]["target_handle"] == c1.dxf.handle
    assert by_text["1#离心泵"]["target_type"] == "CIRCLE"
    assert by_text["1#离心泵"]["target_layer"] == "EQUIP"

    assert "2#循环泵" in by_text
    assert by_text["2#循环泵"]["target_handle"] == ins.dxf.handle
    assert by_text["2#循环泵"]["target_type"] == "INSERT"
    assert by_text["2#循环泵"]["target_block"] == "PUMP_SYM"


def test_build_semantic_graph_respects_search_radius_and_rotation():
    pytest.importorskip("shapely")
    pytest.importorskip("networkx")
    doc, msp = _new_doc()
    c = msp.add_circle((100, 0), radius=5.0)
    msp.add_leader([(100, 30), (120, 50)])
    msp.add_text("远端设备", dxfattribs={"insert": (122, 50), "height": 3.0})

    layer_states = get_layer_states(doc)
    rot_mat = Matrix44.z_rotate(math.radians(90))
    content = extract_content(doc, msp, layer_states, rot_mat=rot_mat)

    # Distance from (100, 30) to circle(100, 0, r=5) is 25.0 -> tight radius 10 excludes it
    res_tight = build_semantic_graph(doc, msp, layer_states, content["texts"], rot_mat=rot_mat, search_radius=10.0)
    assert res_tight["leader_bindings"] == []

    # Larger radius 30 binds cleanly even under 90-deg UCS rotation
    res_wide = build_semantic_graph(doc, msp, layer_states, content["texts"], rot_mat=rot_mat, search_radius=30.0)
    assert len(res_wide["leader_bindings"]) == 1
    assert res_wide["leader_bindings"][0]["target_handle"] == c.dxf.handle


def test_extract_closed_loops_stitching_gaps_border_reject_and_cross_check():
    pytest.importorskip("shapely")
    pytest.importorskip("networkx")
    doc2, msp2 = _new_doc()
    doc2.layers.add("WALL")
    doc2.layers.add("BORDER")
    msp2.add_lwpolyline([(0, 0), (1000, 0), (1000, 800), (0, 800)], close=True, dxfattribs={"layer": "BORDER"})
    msp2.add_lwpolyline([(10, 10), (11, 10), (10, 10.5)], close=True, dxfattribs={"layer": "WALL"})

    # 4 disconnected LINE walls forming a 100 x 50 room (5000.0 area_cad) with 0.3-unit corner gaps
    msp2.add_line((100, 100), (200, 100), dxfattribs={"layer": "WALL"})
    msp2.add_line((200.3, 100), (200, 150), dxfattribs={"layer": "WALL"})
    msp2.add_line((200, 150.3), (100, 150), dxfattribs={"layer": "WALL"})
    msp2.add_line((100, 150), (100, 100.3), dxfattribs={"layer": "WALL"})

    # Enclosed label claiming wrong m^2 area (6200 m^2 instead of ~5000 m^2)
    msp2.add_text("设备间 6200.0㎡", dxfattribs={"insert": (130, 125), "height": 4.0})

    # Second room as closed LWPOLYLINE (40 x 50 = 2000 area_cad) with matching table area
    msp2.add_lwpolyline([(300, 100), (340, 100), (340, 150), (300, 150)], close=True, dxfattribs={"layer": "WALL"})
    msp2.add_text("值班室", dxfattribs={"insert": (310, 125), "height": 4.0})

    layer_states = get_layer_states(doc2)
    content = extract_content(doc2, msp2, layer_states)
    tables = [{"source": "acad_table", "rows": ["房间名称  |  面积", "值班室  |  2000.0 m²"]}]

    res = extract_closed_loops_and_cross_check(
        doc2, msp2, layer_states, content["texts"], tables, gap_tol=0.5,
    )

    assert res["loop_count"] == 2
    areas = sorted(lp["area_cad"] for lp in res["loops"])
    assert areas[0] == pytest.approx(2000.0, rel=1e-2)
    assert areas[1] == pytest.approx(5000.0, rel=2e-2)

    checks = res["area_cross_checks"]
    assert len(checks) == 2
    mismatches = [c for c in checks if not c["match"]]
    matches = [c for c in checks if c["match"]]
    assert len(mismatches) == 1
    assert mismatches[0]["claimed_m2"] == pytest.approx(6200.0)
    assert res["mismatch_count"] == 1
    assert len(matches) == 1
    assert matches[0]["claimed_m2"] == pytest.approx(2000.0)


def test_audit_cad_unified_runner():
    pytest.importorskip("shapely")
    pytest.importorskip("networkx")
    doc, msp = _new_doc()
    d = msp.add_linear_dim(base=(0, 10), p1=(0, 0), p2=(100, 0), text="250")
    d.render()
    c = msp.add_circle((50, 50), radius=5.0)
    msp.add_leader([(55, 50), (80, 70)])
    msp.add_text("阀门V1", dxfattribs={"insert": (82, 70), "height": 3.0})
    msp.add_lwpolyline([(0, 0), (100, 0), (100, 100), (0, 100)], close=True)
    msp.add_text("机房 10000㎡", dxfattribs={"insert": (40, 40), "height": 3.0})

    layer_states = get_layer_states(doc)
    content = extract_content(doc, msp, layer_states)
    res = audit_cad(doc, msp, layer_states, content["texts"], content["dims"], content["tables"])

    assert set(res.keys()) == {"dimensions", "semantic_graph", "closed_loops"}
    assert res["dimensions"]["checked_count"] == 1
    assert res["dimensions"]["suspect_count"] == 1
    assert res["semantic_graph"]["leader_bindings"][0]["target_handle"] == c.dxf.handle
    assert res["closed_loops"]["loop_count"] == 1
    assert res["closed_loops"]["mismatch_count"] == 0


def test_extract_closed_loops_mm_unit_scale_layer_filter_and_max_segments():
    pytest.importorskip("shapely")
    pytest.importorskip("networkx")
    doc, msp = _new_doc()
    doc.layers.add("A-WALL")
    doc.layers.add("FURN")

    # 10000 x 5000 mm room = 50,000,000 CAD units^2 -> 50.0 m^2 via 1e-6 scale
    msp.add_lwpolyline([(0, 0), (10000, 0), (10000, 5000), (0, 5000)], close=True, dxfattribs={"layer": "A-WALL"})
    msp.add_text("主卧 50.0㎡", dxfattribs={"insert": (5000, 2500), "height": 100.0})

    # Closed polygon on FURN layer (should be excluded when layer_filter="A-WALL")
    msp.add_lwpolyline([(100, 100), (1100, 100), (1100, 1100), (100, 1100)], close=True, dxfattribs={"layer": "FURN"})

    # Extra open segments to test max_segments truncation
    for i in range(5):
        msp.add_line((20000 + i * 10, 0), (20000 + i * 10, 100), dxfattribs={"layer": "A-WALL"})

    layer_states = get_layer_states(doc)
    content = extract_content(doc, msp, layer_states)

    res_filtered = extract_closed_loops_and_cross_check(
        doc, msp, layer_states, content["texts"], [], layer_filter="A-WALL", max_segments=3,
    )
    assert res_filtered["loop_count"] == 1
    assert res_filtered["loops"][0]["layer"] == "A-WALL"
    assert res_filtered["truncated"] is True
    assert len(res_filtered["area_cross_checks"]) == 1
    chk = res_filtered["area_cross_checks"][0]
    assert chk["unit_scale"] == pytest.approx(1e-6)
    assert chk["match"] is True
