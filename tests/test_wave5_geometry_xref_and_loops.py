"""Wave 5 Stream 3 regression suite for geometry, XREF visibility/XCLIP, loop budgets, and geodata:
- #28: Non-unit negative-Z OCS extrusion normalization ((0,0,-0.1) vs (0,0,-1.0) vs (0,0,-2.0)) & zero-normal guard
- #29: Unified block_base_point routing across inspect / query / render / measure / audit
- #32: XREF host frozen-layer overrides (including nested XREFs & nonplot) and XCLIP conservation
- #34: Deterministic closed-loop work budget with clean partial degradation preserving linear metrics
- #39: Multi-insert XREF memoization, 360-degree full-circle ARC ULP boundary, and GEODATA v1/v2/v3 bridge
"""
from __future__ import annotations

import json
import math
import os
import subprocess
from pathlib import Path

import ezdxf
from ezdxf.xclip import XClip
import pytest

REPO = Path(__file__).resolve().parents[1]


def _cli_bin() -> Path:
    for key in ("MAIYULAO_CAD_BIN", "CAD_BIN", "CADPEEK_CLI_BIN"):
        val = os.environ.get(key)
        if val and Path(val).is_file():
            return Path(val)
    dbg = REPO / "rust/cadpeek_rs/target/debug/maiyulao-cad"
    if dbg.is_file():
        return dbg
    return REPO / "rust/cadpeek_rs/target/release/maiyulao-cad"


def _run_cli(
    *args: str,
    env_extra: dict[str, str] | None = None,
    timeout: float = 60.0,
) -> dict:
    env = os.environ.copy()
    for k in (
        "MAIYULAO_CAD_LOOP_BUDGET_MS",
        "CADPEEK_LOOP_BUDGET_MS",
        "MAIYULAO_CAD_LOOP_WORK_BUDGET",
        "CADPEEK_LOOP_WORK_BUDGET",
        "MAIYULAO_CAD_LOOP_MAX_CONTOURS",
        "CADPEEK_LOOP_MAX_CONTOURS",
    ):
        env.pop(k, None)
    if env_extra:
        env.update(env_extra)
    cp = subprocess.run(
        [str(_cli_bin()), *args],
        capture_output=True,
        text=True,
        env=env,
        timeout=timeout,
    )
    assert cp.returncode == 0, f"CLI failed ({cp.returncode}) args={args}\nstdout={cp.stdout}\nstderr={cp.stderr}"
    return json.loads(cp.stdout)


def _attach_relative_xref(host_doc: ezdxf.document.Drawing, name: str, rel_filename: str) -> None:
    host_doc.blocks.new(
        name=name,
        dxfattribs={"flags": ezdxf.lldxf.const.BLK_XREF, "xref_path": rel_filename},
    )


def _norm_box(b: dict | list[float]) -> list[float]:
    if isinstance(b, dict):
        return [float(b["xmin"]), float(b["ymin"]), float(b["xmax"]), float(b["ymax"])]
    assert len(b) == 4
    return [float(v) for v in b]


def _assert_boxes_close(b1: dict | list[float], b2: dict | list[float], abs_tol: float = 1e-4) -> None:
    nb1 = _norm_box(b1)
    nb2 = _norm_box(b2)
    for a, b in zip(nb1, nb2):
        assert math.isfinite(a) and math.isfinite(b)
        assert a == pytest.approx(b, abs=abs_tol), f"bbox mismatch: {nb1} vs {nb2}"


# ---------------------------------------------------------------------------
# Issue #28: Non-unit negative-Z OCS extrusion mirroring & zero-normal guard
# ---------------------------------------------------------------------------


def test_issue28_non_unit_negative_z_extrusion_mirroring_and_zero_normal(tmp_path: Path) -> None:
    snapshots: dict[float, dict] = {}

    for nz in (-0.1, -1.0, -2.0):
        doc = ezdxf.new("R2010")
        ext = (0.0, 0.0, nz)
        blk = doc.blocks.new("SUB_OCS")
        blk.add_lwpolyline([(0.0, 0.0), (4.0, 0.0), (4.0, 2.0), (0.0, 2.0)], close=True)

        msp = doc.modelspace()
        # TEXT at OCS (2, 3) under -Z arbitrary axis reflection -> WCS x = -2.0
        msp.add_text("MIR", dxfattribs={"insert": (2.0, 3.0, 0.0), "height": 1.0, "extrusion": ext})
        # CIRCLE at OCS (10, 5) -> WCS (-10, 5)
        msp.add_circle((10.0, 5.0, 0.0), radius=2.0, dxfattribs={"extrusion": ext})
        # ARC at OCS (10, -5), r=3, 0..90 deg -> WCS center (-10, -5), 90..180 deg
        msp.add_arc((10.0, -5.0, 0.0), radius=3.0, start_angle=0.0, end_angle=90.0, dxfattribs={"extrusion": ext})
        # Closed LWPOLYLINE with bulge under -Z extrusion
        msp.add_lwpolyline(
            [(20.0, 0.0, 0.0, 0.0, 0.5), (26.0, 0.0, 0.0, 0.0, 0.0), (26.0, 4.0, 0.0, 0.0, 0.0), (20.0, 4.0, 0.0, 0.0, 0.0)],
            close=True,
            dxfattribs={"extrusion": ext},
        )
        # INSERT at OCS (6, 8) under -Z extrusion -> WCS insert x = -6.0
        msp.add_blockref("SUB_OCS", (6.0, 8.0, 0.0), dxfattribs={"extrusion": ext})

        p = tmp_path / f"ocs_{str(nz).replace('-', 'm').replace('.', '_')}.dxf"
        doc.saveas(p)

        ins = _run_cli("inspect", str(p), "--json")["inspect"]
        qry = _run_cli("query", str(p), "--layout", "Model", "--json")
        meas = _run_cli("measure", str(p), "--layout", "Model", "--no-rotate", "--json")
        aud = _run_cli("audit", str(p), "--layout", "Model", "--no-rotate", "--json")
        out_png = tmp_path / f"{p.stem}.png"
        rnd = _run_cli("render", str(p), "--layout", "Model", "-o", str(out_png), "--no-rotate", "--json")

        # TEXT anchor in inspect.texts must mirror to x = -2.0 regardless of -Z magnitude
        texts = [t for t in ins.get("texts", []) if t.get("text") == "MIR"]
        assert len(texts) == 1
        tx_pos = [float(texts[0]["x"]), float(texts[0]["y"])]
        assert tx_pos == pytest.approx([-2.0, 3.0], abs=1e-6), f"expected (-2.0, 3.0) for nz={nz}, got {texts[0]}"

        _assert_boxes_close(ins["bbox"], rnd["bbox"], abs_tol=1e-3)
        assert meas["total_net_area"] == pytest.approx(aud["total_net_area_cad"], rel=1e-8)

        by_type = {
            (
                e.get("etype") or e.get("dxftype") or e.get("type"),
                round(e["bbox"][0], 6),
                round(e["bbox"][1], 6),
                round(e["bbox"][2], 6),
                round(e["bbox"][3], 6),
            )
            for e in qry["entities"]
        }
        snapshots[nz] = {
            "inspect_bbox": ins["bbox"],
            "render_bbox": rnd["bbox"],
            "query_entities": by_type,
            "net_area": meas["total_net_area"],
            "linear_length": meas["total_linear_length"],
            "text_pos": tx_pos,
        }

    base = snapshots[-1.0]
    for nz in (-0.1, -2.0):
        cur = snapshots[nz]
        _assert_boxes_close(cur["inspect_bbox"], base["inspect_bbox"], abs_tol=1e-6)
        _assert_boxes_close(cur["render_bbox"], base["render_bbox"], abs_tol=1e-6)
        assert cur["query_entities"] == base["query_entities"]
        assert cur["net_area"] == pytest.approx(base["net_area"], rel=1e-12)
        assert cur["linear_length"] == pytest.approx(base["linear_length"], rel=1e-12)
        assert cur["text_pos"] == pytest.approx(base["text_pos"], abs=1e-6)

    # Degenerate (0, 0, 0) extrusion in raw DXF must fall back cleanly without NaN
    zero_dxf = tmp_path / "zero_extrusion.dxf"
    cdoc = ezdxf.new("R2010")
    cdoc.modelspace().add_circle((5.0, 7.0, 0.0), radius=2.0)
    cdoc.modelspace().add_text("ZERO_EXT", dxfattribs={"insert": (2.0, 3.0, 0.0), "height": 1.0})
    cdoc.saveas(zero_dxf)
    # Inject degenerate 210=0, 220=0, 230=0 onto CIRCLE before AcDbCircle / end of entity
    raw_txt = zero_dxf.read_text(encoding="utf-8")
    raw_txt = raw_txt.replace("AcDbCircle\n", "AcDbCircle\n210\n0.0\n220\n0.0\n230\n0.0\n", 1)
    zero_dxf.write_text(raw_txt, encoding="utf-8")

    z_ins = _run_cli("inspect", str(zero_dxf), "--json")["inspect"]
    z_meas = _run_cli("measure", str(zero_dxf), "--layout", "Model", "--json")
    assert all(math.isfinite(v) for v in _norm_box(z_ins["bbox"]))
    assert z_meas["total_net_area"] == pytest.approx(math.pi * 4.0, rel=1e-6)


# ---------------------------------------------------------------------------
# Issue #29: Non-zero block base_point cross-pipeline conservation
# ---------------------------------------------------------------------------


def test_issue29_nonzero_block_base_point_cross_pipeline_conservation(tmp_path: Path) -> None:
    doc = ezdxf.new("R2010")

    leaf = doc.blocks.new("LEAF_BP", base_point=(10.0, 20.0, 0.0))
    # Local rect [10..15, 20..24] -> relative to leaf base_point (10,20) is [0..5, 0..4] (area 20)
    leaf.add_lwpolyline([(10.0, 20.0), (15.0, 20.0), (15.0, 24.0), (10.0, 24.0)], close=True)

    outer = doc.blocks.new("OUTER_BP", base_point=(50.0, 70.0, 0.0))
    # Local rect [50..60, 70..76] -> relative to outer base_point (50,70) is [0..10, 0..6] (area 60)
    outer.add_lwpolyline([(50.0, 70.0), (60.0, 70.0), (60.0, 76.0), (50.0, 76.0)], close=True)
    # Place LEAF_BP at (50, 90) inside OUTER_BP -> relative to (50,70) is (0, 20), spanning [0..5, 20..24]
    outer.add_blockref("LEAF_BP", (50.0, 90.0, 0.0))

    msp = doc.modelspace()
    # Insert OUTER_BP at (200, 300), rotated +90 deg, scaled (2.0, 3.0):
    # Relative [0..10, 0..6] scaled -> [0..20, 0..18], rotated 90 deg -> [-18..0, 0..20] + (200,300) = [182..200, 300..320] (area 360)
    # Relative [0..5, 20..24] scaled -> [0..10, 60..72], rotated 90 deg -> [-72..-60, 0..10] + (200,300) = [128..140, 300..310] (area 120)
    # Combined exact WCS bbox: [128.0, 300.0, 200.0, 320.0], total net area = 480.0
    msp.add_blockref(
        "OUTER_BP",
        (200.0, 300.0, 0.0),
        dxfattribs={"rotation": 90.0, "xscale": 2.0, "yscale": 3.0},
    )

    p = tmp_path / "nonzero_base_point.dxf"
    doc.saveas(p)

    ins = _run_cli("inspect", str(p), "--json")["inspect"]
    qry = _run_cli("query", str(p), "--layout", "Model", "--json")
    meas = _run_cli("measure", str(p), "--layout", "Model", "--no-rotate", "--json")
    aud = _run_cli("audit", str(p), "--layout", "Model", "--no-rotate", "--json")
    out_png = tmp_path / "nonzero_base_point.png"
    rnd = _run_cli("render", str(p), "--layout", "Model", "-o", str(out_png), "--no-rotate", "--json")

    expected_bbox = [128.0, 300.0, 200.0, 320.0]
    _assert_boxes_close(ins["bbox"], expected_bbox, abs_tol=1e-4)
    _assert_boxes_close(rnd["bbox"], expected_bbox, abs_tol=1e-4)
    assert len(qry["entities"]) == 2
    assert meas["total_net_area"] == pytest.approx(480.0, rel=1e-8)
    assert aud["total_net_area_cad"] == pytest.approx(480.0, rel=1e-8)


# ---------------------------------------------------------------------------
# Issue #32: XREF frozen layers (nested + nonplot) & XCLIP conservation
# ---------------------------------------------------------------------------


def test_issue32_xref_frozen_layers_and_xclip_cross_pipeline_conservation(tmp_path: Path) -> None:
    # 1. Nested XREF chain (host -> xr1 -> xr2) + host-frozen XREF layers + host-nonplot XREF layer
    xr2_path = tmp_path / "xr2_leaf.dxf"
    xr2 = ezdxf.new("R2010")
    xr2.layers.add("DEEP_ACTIVE")
    xr2.layers.add("DEEP_FROZEN")
    xr2.modelspace().add_lwpolyline(
        [(0.0, 50.0), (10.0, 50.0), (10.0, 60.0), (0.0, 60.0)],
        close=True,
        dxfattribs={"layer": "DEEP_ACTIVE"},
    )
    xr2.modelspace().add_lwpolyline(
        [(-900.0, -900.0), (-800.0, -900.0), (-800.0, -800.0), (-900.0, -800.0)],
        close=True,
        dxfattribs={"layer": "DEEP_FROZEN"},
    )
    xr2.saveas(xr2_path)

    xr1_path = tmp_path / "xr1_mid.dxf"
    xr1 = ezdxf.new("R2010")
    xr1.layers.add("WALL")
    xr1.layers.add("FROZEN")
    xr1.layers.add("NONPLOT")
    # Nested local block inside XREF1 with entities on FROZEN and on layer "0"
    sub = xr1.blocks.new("X1_LOCAL_BLK")
    sub.add_lwpolyline(
        [(500.0, 500.0), (600.0, 500.0), (600.0, 600.0), (500.0, 600.0)],
        close=True,
        dxfattribs={"layer": "FROZEN"},
    )
    xr1.modelspace().add_blockref("X1_LOCAL_BLK", (0.0, 0.0), dxfattribs={"layer": "WALL"})
    # Active 40x30 rect (area 1200)
    xr1.modelspace().add_lwpolyline(
        [(0.0, 0.0), (40.0, 0.0), (40.0, 30.0), (0.0, 30.0)],
        close=True,
        dxfattribs={"layer": "WALL"},
    )
    # Frozen outlier [200..300, 200..300]
    xr1.modelspace().add_lwpolyline(
        [(200.0, 200.0), (300.0, 200.0), (300.0, 300.0), (200.0, 300.0)],
        close=True,
        dxfattribs={"layer": "FROZEN"},
    )
    # Visible but non-plottable 10x10 rect [0..10, 35..45] (visible in bbox/render, excluded from default measure/audit)
    xr1.modelspace().add_lwpolyline(
        [(0.0, 35.0), (10.0, 35.0), (10.0, 45.0), (0.0, 45.0)],
        close=True,
        dxfattribs={"layer": "NONPLOT"},
    )
    _attach_relative_xref(xr1, "XR2", xr2_path.name)
    xr1.modelspace().add_blockref("XR2", (0.0, 0.0), dxfattribs={"layer": "WALL"})
    xr1.saveas(xr1_path)

    host_path = tmp_path / "host_frozen.dxf"
    host = ezdxf.new("R2010")
    # Host freezes XR1|FROZEN and XR1|XR2|DEEP_FROZEN, and sets XR1|NONPLOT plot=0
    l_f1 = host.layers.add("XR1|FROZEN")
    l_f1.freeze()
    l_f2 = host.layers.add("XR1|XR2|DEEP_FROZEN")
    l_f2.freeze()
    l_np = host.layers.add("XR1|NONPLOT")
    l_np.dxf.plot = 0
    _attach_relative_xref(host, "XR1", xr1_path.name)
    host.modelspace().add_blockref("XR1", (0.0, 0.0))
    host.saveas(host_path)

    ins = _run_cli("inspect", str(host_path), "--json")["inspect"]
    meas = _run_cli("measure", str(host_path), "--layout", "Model", "--no-rotate", "--json")
    aud = _run_cli("audit", str(host_path), "--layout", "Model", "--no-rotate", "--json")
    rnd = _run_cli(
        "render",
        str(host_path),
        "--layout",
        "Model",
        "-o",
        str(tmp_path / "host_frozen.png"),
        "--no-rotate",
        "--json",
    )

    # Visible geometry: WALL [0..40, 0..30], NONPLOT [0..10, 35..45], XR2 DEEP_ACTIVE [0..10, 50..60]
    # Both FROZEN [200..600] and DEEP_FROZEN [-900..-800] must be completely excluded!
    _assert_boxes_close(ins["bbox"], [0.0, 0.0, 40.0, 60.0], abs_tol=1e-4)
    _assert_boxes_close(rnd["bbox"], [0.0, 0.0, 40.0, 60.0], abs_tol=1e-4)
    # Plottable measured area: WALL (1200) + DEEP_ACTIVE (100) = 1300 (XR1|NONPLOT 100 excluded!)
    assert meas["total_net_area"] == pytest.approx(1300.0, rel=1e-8)
    assert aud["total_net_area_cad"] == pytest.approx(1300.0, rel=1e-8)

    # 2. XREF with polygonal XCLIP, disabled XCLIP, and inverted XCLIP
    xclip_xref_path = tmp_path / "xref_geom.dxf"
    xclip_xref = ezdxf.new("R2010")
    # Two disjoint squares inside XREF: left [10..30, 10..30] (area 400) and right [70..90, 70..90] (area 400)
    xclip_xref.modelspace().add_lwpolyline(
        [(10.0, 10.0), (30.0, 10.0), (30.0, 30.0), (10.0, 30.0)], close=True
    )
    xclip_xref.modelspace().add_lwpolyline(
        [(70.0, 70.0), (90.0, 70.0), (90.0, 90.0), (70.0, 90.0)], close=True
    )
    xclip_xref.saveas(xclip_xref_path)

    # 2a. Polygonal (triangle) XCLIP keeping ONLY left square [10..30, 10..30]
    poly_host_path = tmp_path / "host_poly_xclip.dxf"
    poly_host = ezdxf.new("R2010")
    _attach_relative_xref(poly_host, "XGEOM", xclip_xref_path.name)
    ref_poly = poly_host.modelspace().add_blockref("XGEOM", (0.0, 0.0))
    XClip(ref_poly).set_block_clipping_path([(0.0, 0.0), (65.0, 0.0), (0.0, 65.0)])
    poly_host.saveas(poly_host_path)

    p_ins = _run_cli("inspect", str(poly_host_path), "--json")["inspect"]
    p_rnd = _run_cli(
        "render",
        str(poly_host_path),
        "--layout",
        "Model",
        "-o",
        str(tmp_path / "poly_xclip.png"),
        "--no-rotate",
        "--json",
    )
    p_meas = _run_cli("measure", str(poly_host_path), "--layout", "Model", "--no-rotate", "--json")
    p_aud = _run_cli("audit", str(poly_host_path), "--layout", "Model", "--no-rotate", "--json")
    _assert_boxes_close(p_ins["bbox"], [10.0, 10.0, 30.0, 30.0], abs_tol=1e-4)
    _assert_boxes_close(p_rnd["bbox"], [10.0, 10.0, 30.0, 30.0], abs_tol=1e-4)
    assert p_meas["total_net_area"] == pytest.approx(400.0, rel=1e-8)
    assert p_aud["total_net_area_cad"] == pytest.approx(400.0, rel=1e-8)

    # 2b. Inverted XCLIP on the same triangle keeps ONLY right square [70..90, 70..90]
    inv_host_path = tmp_path / "host_inv_xclip.dxf"
    xc_inv = XClip(ref_poly)
    xc_inv.invert_clipping_path(
        extents=[(0.0, 0.0), (100.0, 100.0)],
        ignore_acad_compatibility=True,
    )
    poly_host.saveas(inv_host_path)

    i_ins = _run_cli("inspect", str(inv_host_path), "--json")["inspect"]
    i_rnd = _run_cli(
        "render",
        str(inv_host_path),
        "--layout",
        "Model",
        "-o",
        str(tmp_path / "inv_xclip.png"),
        "--no-rotate",
        "--json",
    )
    i_meas = _run_cli("measure", str(inv_host_path), "--layout", "Model", "--no-rotate", "--json")
    i_aud = _run_cli("audit", str(inv_host_path), "--layout", "Model", "--no-rotate", "--json")
    _assert_boxes_close(i_ins["bbox"], [70.0, 70.0, 90.0, 90.0], abs_tol=1e-4)
    _assert_boxes_close(i_rnd["bbox"], [70.0, 70.0, 90.0, 90.0], abs_tol=1e-4)
    assert i_meas["total_net_area"] == pytest.approx(400.0, rel=1e-8)
    assert i_aud["total_net_area_cad"] == pytest.approx(400.0, rel=1e-8)

    # 2c. Disabled XCLIP (clip_on == 0) restores full unclipped geometry [10..90, 10..90] (area 800)
    dis_host_path = tmp_path / "host_dis_xclip.dxf"
    xc_inv.disable_clipping()
    poly_host.saveas(dis_host_path)

    d_ins = _run_cli("inspect", str(dis_host_path), "--json")["inspect"]
    d_rnd = _run_cli(
        "render",
        str(dis_host_path),
        "--layout",
        "Model",
        "-o",
        str(tmp_path / "dis_xclip.png"),
        "--no-rotate",
        "--json",
    )
    d_meas = _run_cli("measure", str(dis_host_path), "--layout", "Model", "--no-rotate", "--json")
    d_aud = _run_cli("audit", str(dis_host_path), "--layout", "Model", "--no-rotate", "--json")
    _assert_boxes_close(d_ins["bbox"], [10.0, 10.0, 90.0, 90.0], abs_tol=1e-4)
    _assert_boxes_close(d_rnd["bbox"], [10.0, 10.0, 90.0, 90.0], abs_tol=1e-4)
    assert d_meas["total_net_area"] == pytest.approx(800.0, rel=1e-8)
    assert d_aud["total_net_area_cad"] == pytest.approx(800.0, rel=1e-8)


# ---------------------------------------------------------------------------
# Issue #34: Deterministic closed-loop work budget with partial output
# ---------------------------------------------------------------------------


def test_straight_overlay_budget_counts_interacting_edges(tmp_path: Path) -> None:
    def rectangles(name: str, step: float) -> Path:
        doc = ezdxf.new("R2010")
        msp = doc.modelspace()
        for i in range(48):
            x = i * step
            msp.add_lwpolyline([(x, 0), (x + 100, 0), (x + 100, 50), (x, 50)], close=True)
        path = tmp_path / name
        doc.saveas(path)
        return path

    def measure(path: Path, *flags: str, limit: int = 20_000) -> dict:
        return _run_cli(
            "measure", str(path), "--layout", "Model", "--no-rotate", "--json", *flags,
            env_extra={"MAIYULAO_CAD_LOOP_WORK_BUDGET": str(limit)},
        )

    # Same number of vertices and one connected component in both cases.
    # Only neighbors meet in the chain, but every pair shares collinear spans in the stack.
    chain = measure(rectangles("chain.dxf", 95.0))
    assert not chain["degraded"]
    assert chain["total_net_area"] == pytest.approx((100 + 47 * 95) * 50)

    stack = rectangles("stack.dxf", 0.25)
    full = measure(stack, limit=1_000_000)
    assert not full["degraded"]
    assert full["total_net_area"] == pytest.approx((100 + 47 * 0.25) * 50)
    partial = measure(stack)
    assert partial["degraded"]
    assert partial["area_certainty"] == "partial"
    assert partial["area_m2_unavailable_reason"] == "loop_budget_exceeded"
    assert partial["total_linear_length"] == full["total_linear_length"]
    assert partial["total_visible_entities"] == full["total_visible_entities"]
    first = measure(stack, "--loops")
    second = measure(stack, "--loops")
    assert first["loop_work_used"] > first["loop_work_limit"] == 20_000
    assert any("stage=boolean_overlay" in reason for reason in first["partial_reasons"])
    assert first["partial_reasons"] == second["partial_reasons"]
    assert first["loop_work_used"] == second["loop_work_used"]


def test_issue34_deterministic_loop_work_budget_partial_degradation(tmp_path: Path) -> None:
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    # Dense 28x28 line grid (27*27 = 729 stitched faces, > 4,000 work units) + 40 overlapping closed rectangles
    n_lines = 28
    span = 270.0
    for i in range(n_lines):
        coord = i * 10.0
        msp.add_line((0.0, coord), (span, coord))
        msp.add_line((coord, 0.0), (coord, span))
    for k in range(40):
        ox = 320.0 + (k % 10) * 6.0
        oy = (k // 10) * 6.0
        msp.add_lwpolyline([(ox, oy), (ox + 10.0, oy), (ox + 10.0, oy + 10.0), (ox, oy + 10.0)], close=True)

    p = tmp_path / "loop_heavy.dxf"
    doc.saveas(p)

    # 1. Unbudgeted baseline is exact
    full_meas = _run_cli("measure", str(p), "--layout", "Model", "--no-rotate", "--json")
    assert full_meas["ok"] is True
    assert full_meas["degraded"] is False
    assert full_meas["area_certainty"] == "exact"
    assert full_meas["total_net_area"] > 22_500.0

    # 2. Tight budget via both CADPEEK_LOOP_BUDGET_MS and MAIYULAO_CAD_LOOP_WORK_BUDGET
    for env_cfg in (
        {"CADPEEK_LOOP_BUDGET_MS": "1"},
        {"MAIYULAO_CAD_LOOP_WORK_BUDGET": "150"},
    ):
        b1 = _run_cli("measure", str(p), "--layout", "Model", "--no-rotate", "--json", env_extra=env_cfg)
        b2 = _run_cli("measure", str(p), "--layout", "Model", "--no-rotate", "--json", env_extra=env_cfg)
        l1 = _run_cli("measure", str(p), "--layout", "Model", "--no-rotate", "--loops", "--json", env_extra=env_cfg)
        l2 = _run_cli("measure", str(p), "--layout", "Model", "--no-rotate", "--loops", "--json", env_extra=env_cfg)

        assert b1["ok"] is True
        assert b1["degraded"] is True
        assert b1["area_certainty"] == "partial"
        assert any("loop_budget_exceeded" in r for r in b1.get("degraded_reasons", []))
        assert b1.get("area_m2_unavailable_reason") == "loop_budget_exceeded"

        # Linear lengths & entity statistics MUST never be dropped on loop budget exceedance
        assert b1["total_linear_length"] == pytest.approx(full_meas["total_linear_length"], rel=1e-12)
        assert b1["total_visible_entities"] == full_meas["total_visible_entities"]

        # Loops report & audit expose structured partial_reasons + work counters + elapsed_ms
        assert l1["ok"] is True
        assert l1["degraded"] is True
        assert l1["area_certainty"] == "partial"
        assert any("loop_budget_exceeded" in r for r in l1.get("partial_reasons", []))
        assert l1["loop_work_used"] > l1["loop_work_limit"] > 0
        assert isinstance(l1["loop_elapsed_ms"], int)

        # 100% deterministic across repeated runs (zero wall-clock non-determinism)
        assert b1["degraded_reasons"] == b2["degraded_reasons"]
        assert b1["total_net_area"] == b2["total_net_area"]
        assert l1["loop_work_used"] == l2["loop_work_used"]
        assert l1["partial_reasons"] == l2["partial_reasons"]

    # 3. Audit also degrades cleanly with partial certainty + partial_reasons + work counters under budget
    b_aud = _run_cli(
        "audit",
        str(p),
        "--layout",
        "Model",
        "--no-rotate",
        "--json",
        env_extra={"MAIYULAO_CAD_LOOP_WORK_BUDGET": "150"},
    )
    assert b_aud["ok"] is True
    assert b_aud["degraded"] is True
    assert b_aud["area_certainty"] == "partial"
    assert any("loop_budget_exceeded" in r for r in b_aud.get("degraded_reasons", []))
    assert any("loop_budget_exceeded" in r for r in b_aud.get("partial_reasons", []))
    assert b_aud["loop_work_used"] > b_aud["loop_work_limit"] > 0
    assert isinstance(b_aud["loop_elapsed_ms"], int)


# ---------------------------------------------------------------------------
# Issue #39: Multi-insert XREF, 360-degree full-circle ARC, & GEODATA bridge
# ---------------------------------------------------------------------------


def test_issue39_multi_insert_xref_full_circle_arc_and_geodata_version_bridge(tmp_path: Path) -> None:
    # 1. (#39.1) Multi-insert of the same XREF (8 placements with varying positions & rotations)
    unit_xref_path = tmp_path / "plate_unit.dxf"
    ux = ezdxf.new("R2010")
    # 10x10 outer square minus r=2 inner hole -> net area = 100 - 4*pi
    ux.modelspace().add_lwpolyline([(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)], close=True)
    ux.modelspace().add_circle((5.0, 5.0), radius=2.0)
    ux.saveas(unit_xref_path)

    multi_host_path = tmp_path / "multi_xref_host.dxf"
    mh = ezdxf.new("R2010")
    _attach_relative_xref(mh, "PLATE", unit_xref_path.name)
    for idx in range(8):
        gx = (idx % 4) * 30.0
        gy = (idx // 4) * 30.0
        mh.modelspace().add_blockref("PLATE", (gx, gy), dxfattribs={"rotation": 90.0 * (idx % 4)})
    mh.saveas(multi_host_path)

    m_ins = _run_cli("inspect", str(multi_host_path), "--json")["inspect"]
    m_rnd = _run_cli(
        "render",
        str(multi_host_path),
        "--layout",
        "Model",
        "-o",
        str(tmp_path / "multi_xref.png"),
        "--no-rotate",
        "--json",
    )
    m_meas = _run_cli("measure", str(multi_host_path), "--layout", "Model", "--no-rotate", "--json")
    m_aud = _run_cli("audit", str(multi_host_path), "--layout", "Model", "--no-rotate", "--json")
    _assert_boxes_close(m_ins["bbox"], m_rnd["bbox"], abs_tol=1e-4)
    expected_single_net = 100.0 - 4.0 * math.pi
    assert m_meas["total_net_area"] == pytest.approx(8.0 * expected_single_net, rel=1e-5)
    assert m_aud["total_net_area_cad"] == pytest.approx(8.0 * expected_single_net, rel=1e-5)

    # 2. (#39.2) 360-degree full-circle ARCs (0..360, 20..380 ULP boundary, and -Z flipped) vs 45..45 zero-span ARC
    arc_path = tmp_path / "full_circle_arcs.dxf"
    adoc = ezdxf.new("R2010")
    amsp = adoc.modelspace()
    # Arc 1: standard 0..360 at (0, 0), r=10
    amsp.add_arc((0.0, 0.0), radius=10.0, start_angle=0.0, end_angle=360.0)
    # Arc 2: ULP-drifting 20..380 (380rad - 20rad == TAU + 8.88e-16 in IEEE-754 f64!) at (40, 0), r=5
    amsp.add_arc((40.0, 0.0), radius=5.0, start_angle=20.0, end_angle=380.0)
    # Arc 3: Degenerate zero-span 45..45 far away at (999, 999), r=50 -> MUST NOT leak into bbox, length, or area!
    amsp.add_arc((999.0, 999.0), radius=50.0, start_angle=45.0, end_angle=45.0)
    adoc.saveas(arc_path)

    a_ins = _run_cli("inspect", str(arc_path), "--json")["inspect"]
    a_qry = _run_cli("query", str(arc_path), "--layout", "Model", "--json")
    a_meas = _run_cli("measure", str(arc_path), "--layout", "Model", "--no-rotate", "--json")
    a_aud = _run_cli("audit", str(arc_path), "--layout", "Model", "--no-rotate", "--json")
    a_rnd = _run_cli(
        "render",
        str(arc_path),
        "--layout",
        "Model",
        "-o",
        str(tmp_path / "full_arcs.png"),
        "--no-rotate",
        "--json",
    )

    _assert_boxes_close(a_ins["bbox"], [-10.0, -10.0, 45.0, 10.0], abs_tol=1e-4)
    _assert_boxes_close(a_rnd["bbox"], [-10.0, -10.0, 45.0, 10.0], abs_tol=1e-4)
    assert len(a_qry["entities"]) == 2
    assert all(e["closed"] is True for e in a_qry["entities"])
    expected_arc_len = 2.0 * math.pi * 10.0 + 2.0 * math.pi * 5.0
    expected_arc_area = math.pi * 100.0 + math.pi * 25.0
    assert a_meas["total_linear_length"] == pytest.approx(expected_arc_len, rel=1e-8)
    assert a_meas["total_net_area"] == pytest.approx(expected_arc_area, rel=1e-6)
    assert a_aud["total_net_area_cad"] == pytest.approx(expected_arc_area, rel=1e-6)

    # 3. (#39.3) Cross-version GEODATA bridge (v1 R2007/R2009 + v2 R2010 XML + v3 R2018 WKT2)
    base_geo = ezdxf.new("R2010")
    base_geo.modelspace().add_lwpolyline([(0.0, 0.0), (1000.0, 0.0), (1000.0, 1000.0), (0.0, 1000.0)], close=True)
    gd_v2 = base_geo.modelspace().new_geodata()
    gd_v2.dxf.version = 2
    gd_v2.dxf.coordinate_type = 2
    gd_v2.dxf.design_point = (0.0, 0.0, 0.0)
    gd_v2.dxf.reference_point = (500000.0, 2500000.0, 0.0)
    gd_v2.dxf.horizontal_unit_scale = 1.0
    gd_v2.dxf.north_direction = (0.0, 1.0)
    gd_v2.coordinate_system_definition = (
        '<Dictionary version="1.0"><ProjectedCoordinateSystem id="CGCS2000.GK_CM114E">'
        "<Name>CGCS2000 / 3-degree Gauss-Kruger CM 114E</Name></ProjectedCoordinateSystem>"
        '<Alias id="4547" type="CoordinateSystem"><ObjectId>CGCS2000.GK_CM114E</ObjectId>'
        "<Namespace>EPSG Code</Namespace></Alias></Dictionary>"
    )
    v2_path = tmp_path / "geodata_v2.dxf"
    base_geo.saveas(v2_path)
    v2_ins = _run_cli("inspect", str(v2_path), "--json")["inspect"]
    assert v2_ins["geodata"]["epsg"] == 4547
    assert v2_ins["underlays_and_gis"]["geodata"][0]["epsg_code"] == 4547

    # v3 (R2018) with ISO 19162 WKT2 (`PROJCRS[..., ID["EPSG", 3857]]`) and non-unit north vector (0, 50)
    doc_v3 = ezdxf.new("R2018")
    doc_v3.modelspace().add_lwpolyline([(0.0, 0.0), (50.0, 0.0), (50.0, 50.0), (0.0, 50.0)], close=True)
    gd_v3 = doc_v3.modelspace().new_geodata()
    gd_v3.dxf.version = 3
    gd_v3.dxf.coordinate_type = 2
    gd_v3.dxf.design_point = (0.0, 0.0, 0.0)
    gd_v3.dxf.reference_point = (12958000.0, 4852000.0, 0.0)
    gd_v3.dxf.horizontal_unit_scale = 1.0
    gd_v3.dxf.north_direction = (0.0, 50.0)
    gd_v3.coordinate_system_definition = (
        'PROJCRS["WGS 84 / Pseudo-Mercator",'
        'BASEGEOGCRS["WGS 84",ID["EPSG",4326]],'
        'ID["EPSG",3857]]'
    )
    v3_path = tmp_path / "geodata_v3_wkt2.dxf"
    doc_v3.saveas(v3_path)
    v3_ins = _run_cli("inspect", str(v3_path), "--json")["inspect"]
    assert v3_ins["geodata"]["epsg"] == 3857
    assert v3_ins["geodata"]["north_direction"] == pytest.approx([0.0, 1.0], abs=1e-9)
    assert v3_ins["underlays_and_gis"]["geodata"][0]["epsg_code"] == 3857
    assert v3_ins["underlays_and_gis"]["geodata"][0]["north_direction"] == pytest.approx([0.0, 1.0], abs=1e-9)

    # v1 (R2007/R2009): 301 local key + 303 datum + 304 WKT (EPSG:32650) + legacy code 46 scale + code 52 north + post-93 mesh points (12, 22)
    doc_v1_base = ezdxf.new("R2007")
    doc_v1_base.modelspace().add_lwpolyline([(0.0, 0.0), (20000.0, 0.0), (20000.0, 20000.0), (0.0, 20000.0)], close=True)
    v1_path = tmp_path / "geodata_v1_r2009.dxf"
    doc_v1_base.saveas(v1_path)
    v1_raw = v1_path.read_text(encoding="utf-8")
    geodata_v1_record = (
        "  0\nGEODATA\n  5\nFE01\n330\nC\n100\nAcDbGeoData\n"
        " 90\n1\n 70\n2\n"
        " 10\n0.0\n 20\n0.0\n 30\n0.0\n"
        " 11\n500000.0\n 21\n3450000.0\n 31\n0.0\n"
        " 46\n0.001\n 52\n0.0\n"
        "301\nCUSTOM-V1-KEY\n303\nWGS84\n"
        '304\nPROJCS["WGS 84 / UTM zone 50N",GEOGCS["WGS 84",AUTHORITY["EPSG","4326"]],AUTHORITY["EPSG","32650"]]\n'
        " 93\n2\n"
        " 12\n500100.0\n 22\n3450100.0\n 13\n117.001\n 23\n31.18\n"
        " 12\n500200.0\n 22\n3450200.0\n 13\n117.002\n 23\n31.19\n"
    )
    # Inject GEODATA object right before ENDSEC of OBJECTS section
    obj_marker = "  0\nSECTION\n  2\nOBJECTS\n"
    obj_pos = v1_raw.index(obj_marker)
    endsec_pos = v1_raw.index("  0\nENDSEC\n", obj_pos)
    v1_path.write_text(v1_raw[:endsec_pos] + geodata_v1_record + v1_raw[endsec_pos:], encoding="utf-8")

    v1_ins = _run_cli("inspect", str(v1_path), "--json")["inspect"]
    assert v1_ins["geodata"]["epsg"] == 32650
    assert v1_ins["geodata"]["crs_name"] == "WGS 84 / UTM zone 50N"
    assert v1_ins["geodata"]["scale_factor"] == pytest.approx(0.001, rel=1e-9)
    assert v1_ins["geodata"]["north_direction"] == pytest.approx([0.0, 1.0], abs=1e-9)
    ug_v1 = v1_ins["underlays_and_gis"]["geodata"][0]
    assert ug_v1["epsg_code"] == 32650
    assert ug_v1["crs_name"] == "WGS 84 / UTM zone 50N"
    assert ug_v1["horizontal_unit_scale"] == pytest.approx(0.001, rel=1e-9)
    assert ug_v1["north_direction"] == pytest.approx([0.0, 1.0], abs=1e-9)
