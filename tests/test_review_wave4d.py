"""Regression tests for Wave 4D — Issue #6 remaining Medium/Low items (#6.15–#6.28) + #6.3 & #6.18 verification."""
from __future__ import annotations

import json
import math
import os
import subprocess
from pathlib import Path

import ezdxf
import pytest

ROOT = Path(__file__).resolve().parent.parent
PUBLIC_DWGS = ROOT / "tests" / "fixtures" / "public_dwgs"


def _cad_bin() -> str:
    env_bin = os.environ.get("MAIYULAO_CAD_BIN") or os.environ.get("CAD_BIN")
    if env_bin and Path(env_bin).exists():
        return env_bin
    for rel in (
        "rust/cadpeek_rs/target/debug/maiyulao-cad",
        "rust/cadpeek_rs/target/release/maiyulao-cad",
    ):
        cand = ROOT / rel
        if cand.exists():
            return str(cand)
    pytest.skip("maiyulao-cad binary not built")


def _run_cli(*args: str, check: bool = True) -> subprocess.CompletedProcess[str]:
    proc = subprocess.run(
        [_cad_bin(), *args],
        capture_output=True,
        text=True,
        check=False,
    )
    if check and proc.returncode != 0:
        raise AssertionError(
            f"CLI failed (rc={proc.returncode}): {args}\nSTDOUT:\n{proc.stdout}\nSTDERR:\n{proc.stderr}"
        )
    return proc


def _run_json(*args: str) -> dict:
    proc = _run_cli(*args)
    return json.loads(proc.stdout)


def test_6_3_ucs_rotated_lwpolyline_bulge_bbox(tmp_path: Path) -> None:
    """#6.3: UCS 30° rotated closed LWPOLYLINE with bulge=1 circle preserves full circular bbox."""
    dxf = tmp_path / "ucs_bulge.dxf"
    doc = ezdxf.new("R2010")
    doc.header["$UCSXDIR"] = (math.cos(math.radians(30)), math.sin(math.radians(30)), 0)
    doc.header["$UCSYDIR"] = (-math.sin(math.radians(30)), math.cos(math.radians(30)), 0)
    msp = doc.modelspace()
    msp.add_lwpolyline([(0, 0, 0, 0, 1.0), (100, 0, 0, 0, 1.0)], close=True)
    for i in range(5):
        msp.add_text(f"T{i}", dxfattribs={"height": 3.0, "rotation": 30.0, "insert": (20 + i * 5, 0)})
    doc.saveas(dxf)

    out = _run_json("inspect", str(dxf), "--json", "--fields", "bbox,ucs_deg")
    insp = out.get("inspect", out)
    bb = insp["bbox"]
    assert abs(insp["ucs_deg"] - 30.0) < 1.0
    # Rotated circle of radius 50 centered at (50,0) rotated -30 deg -> center ~(43.30, -25.0), span 100x100
    assert (bb["xmax"] - bb["xmin"]) > 98.0
    assert (bb["ymax"] - bb["ymin"]) > 98.0


def test_6_15_inspect_minsert_matches_query_and_no_silent_2500_cap(tmp_path: Path) -> None:
    """#6.15: 60x60 MINSERT (3600 cells) extracts all 3600 texts in inspect, matching query."""
    dxf = tmp_path / "minsert_60x60.dxf"
    doc = ezdxf.new("R2018")
    blk = doc.blocks.new("CELL_BLK")
    blk.add_text("CELL", dxfattribs={"height": 2.0, "insert": (0, 0)})
    msp = doc.modelspace()
    msp.add_blockref(
        "CELL_BLK",
        (0, 0),
        dxfattribs={"row_count": 60, "column_count": 60, "row_spacing": 20.0, "column_spacing": 10.0},
    )
    doc.saveas(dxf)

    insp = _run_json("inspect", str(dxf), "--json")
    insp_body = insp.get("inspect", insp)
    q = _run_json("query", str(dxf), "--type", "ANY_TEXT", "--limit", "1", "--json")
    assert insp_body["texts_total"] == 3600
    assert q["total"] == 3600


def test_6_16_outer_border_enclosing_sparse_detail_preserved(tmp_path: Path) -> None:
    """#6.16: A3 border enclosing sparse 30x30 detail must NOT be ejected as an outlier."""
    dxf = tmp_path / "a3_sparse.dxf"
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_lwpolyline([(0, 0), (420, 0), (420, 297), (0, 297)], close=True)
    msp.add_lwpolyline([(195, 135), (225, 135), (225, 165), (195, 165)], close=True)
    msp.add_circle((210, 150), 10.0)
    msp.add_line((195, 150), (225, 150))
    msp.add_line((210, 135), (210, 165))
    msp.add_text("DETAIL A", dxfattribs={"height": 3.5, "insert": (196, 168)})
    doc.saveas(dxf)

    out = _run_json("inspect", str(dxf), "--json", "--fields", "bbox,extents_bbox,bbox_outliers_excluded")
    insp = out.get("inspect", out)
    bb = insp["bbox"]
    assert insp["bbox_outliers_excluded"] == 0
    assert bb["xmin"] <= 0.1 and bb["xmax"] >= 419.9
    assert bb["ymin"] <= 0.1 and bb["ymax"] >= 296.9

    jpg = tmp_path / "a3_sparse.jpg"
    rend = _run_json("render", str(dxf), "-o", str(jpg), "--json")
    rbb = rend["bbox"]
    assert rbb[0] <= 0.1 and rbb[2] >= 419.9
    assert rbb[1] <= 0.1 and rbb[3] >= 296.9


def test_6_16_giant_corrupted_text_still_excluded(tmp_path: Path) -> None:
    """#6.16 safety guard: giant corrupted TEXT (height=1e9) enclosing drawing is STILL ejected."""
    dxf = tmp_path / "giant_text.dxf"
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_lwpolyline([(0, 0), (100, 0), (100, 100), (0, 100)], close=True)
    msp.add_line((0, 50), (100, 50))
    msp.add_line((50, 0), (50, 100))
    msp.add_text("CORRUPT", dxfattribs={"height": 1e9, "insert": (-1e8, -1e8)})
    doc.saveas(dxf)

    out = _run_json("inspect", str(dxf), "--json", "--fields", "bbox,bbox_outliers_excluded")
    insp = out.get("inspect", out)
    bb = insp["bbox"]
    assert insp["bbox_outliers_excluded"] >= 1
    assert bb["xmax"] - bb["xmin"] < 500.0


def test_6_17_empty_drawing_consistent_across_inspect_render_svg_pdf(tmp_path: Path) -> None:
    """#6.17: Empty drawing never fabricates [0,0,100,100] in raster/SVG; returns EMPTY_DRAWING."""
    empty_dwg = PUBLIC_DWGS / "ACadSharp_geoloc.dwg"
    assert empty_dwg.exists()

    insp = _run_json("inspect", str(empty_dwg), "--json")
    insp_body = insp.get("inspect", insp)
    assert insp_body["bbox"] is None

    for ext in ("jpg", "svg", "pdf"):
        out_path = tmp_path / f"empty.{ext}"
        proc = _run_cli("render", str(empty_dwg), "-o", str(out_path), "--json", check=False)
        assert proc.returncode != 0
        payload = json.loads(proc.stdout)
        assert payload.get("ok") is False
        assert payload.get("error_code") == "EMPTY_DRAWING"


def test_6_18_overlapping_line_rects_match_polyline_union_area(tmp_path: Path) -> None:
    """#6.18: Partially overlapping LINE rectangles equal closed POLYLINE union area (1200.0)."""
    dxf_line = tmp_path / "overlap_lines.dxf"
    doc = ezdxf.new("R12")
    msp = doc.modelspace()
    for a, b in [
        ((0, 0), (40, 0)), ((40, 0), (40, 20)), ((40, 20), (0, 20)), ((0, 20), (0, 0)),
        ((10, -10), (30, -10)), ((30, -10), (30, 30)), ((30, 30), (10, 30)), ((10, 30), (10, -10)),
    ]:
        msp.add_line(a, b)
    doc.saveas(dxf_line)

    dxf_poly = tmp_path / "overlap_polys.dxf"
    doc2 = ezdxf.new("R12")
    msp2 = doc2.modelspace()
    msp2.add_polyline2d([(0, 0), (40, 0), (40, 20), (0, 20)], close=True)
    msp2.add_polyline2d([(10, -10), (30, -10), (30, 30), (10, 30)], close=True)
    doc2.saveas(dxf_poly)

    m_line = _run_json("measure", str(dxf_line), "--loops", "--json")
    m_poly = _run_json("measure", str(dxf_poly), "--loops", "--json")
    assert abs(m_line["total_net_area"] - 1200.0) < 1e-6
    assert abs(m_poly["total_net_area"] - 1200.0) < 1e-6


def test_6_20_diagonal_disjoint_circles_exact_analytic_area(tmp_path: Path) -> None:
    """#6.20: 64 diagonal circles with overlapping bboxes but disjoint disks yield exact 64*100*pi."""
    dxf = tmp_path / "diag_circles_64.dxf"
    doc = ezdxf.new("R12")
    msp = doc.modelspace()
    for i in range(64):
        msp.add_circle((15.0 * i, 15.0 * i), 10.0)
    doc.saveas(dxf)

    out = _run_json("measure", str(dxf), "--loops", "--limit", "0", "--no-vertices", "--json")
    expected = 64.0 * 100.0 * math.pi
    assert out["total_net_area"] is not None
    assert abs(out["total_net_area"] - expected) < 1e-5
    assert out["area_certainty"] == "exact"
    assert not any("conic_overlay_point_budget" in r for r in out.get("degraded_reasons", []))


def test_6_21_gap_snap_prefers_closer_dangling_partner_over_farther_branch(tmp_path: Path) -> None:
    """#6.21: Tangent-ray L-corner extension recovers exact 5000.0 corner and unrelated branch at dist=2.83 does not steal snap."""
    def make_dxf(path: Path, with_branch: bool) -> None:
        doc = ezdxf.new("R12")
        msp = doc.modelspace()
        msp.add_line((0, 0), (98, 0))
        msp.add_line((100, 0), (100, 50))
        msp.add_line((100, 50), (0, 50))
        msp.add_line((0, 50), (0, 0))
        if with_branch:
            msp.add_line((100, 2), (120, 2))
        doc.saveas(path)

    p1 = tmp_path / "gap_plain.dxf"
    p2 = tmp_path / "gap_branch.dxf"
    make_dxf(p1, False)
    make_dxf(p2, True)

    r1 = _run_json("measure", str(p1), "--loops", "--gap-tol", "3", "--json")
    r2 = _run_json("measure", str(p2), "--loops", "--gap-tol", "3", "--json")
    assert abs(r1["total_net_area"] - 5000.0) < 1e-3
    assert abs(r2["total_net_area"] - r1["total_net_area"]) < 1e-3


def test_6_22_paperspace_bbox_filters_viewports_and_model_visible_union() -> None:
    """#6.22: PaperSpace --bbox outside viewports excludes viewports and sets model_visible_union=0."""
    dwg = PUBLIC_DWGS / "blocks_and_tables_-_metric.dwg"
    assert dwg.exists()
    out = _run_json(
        "measure",
        str(dwg),
        "--loops",
        "--layout",
        "ISO A1",
        "--bbox",
        "0,0,1,1",
        "--json",
    )
    assert out["total"] == 0
    assert out["total_net_area"] == 0.0
    assert out["viewports"] == []
    assert out["model_visible_union"]["total_net_area"] == 0.0
    assert out["model_visible_union"]["total_gross_area"] == 0.0


def test_6_23_and_6_24_multi_layout_measure_no_mixed_sum_and_no_fake_zero_length() -> None:
    """#6.23 & #6.24: layout=all across Model+PaperSpace sets mixed totals to null+reason; loops sets linear_length to null+reason."""
    dwg = PUBLIC_DWGS / "blocks_and_tables_-_metric.dwg"
    assert dwg.exists()

    cli_stats = _run_json("measure", str(dwg), "--layout", "all", "--json")
    assert cli_stats["total_net_area"] is None
    assert cli_stats["total_net_area_unavailable_reason"] == "mixed_layout_coordinate_systems"
    assert cli_stats["total_linear_length"] is None
    assert cli_stats["total_linear_length_unavailable_reason"] == "mixed_layout_coordinate_systems"

    cli_loops = _run_json("measure", str(dwg), "--layout", "all", "--loops", "--limit", "1", "--no-vertices", "--json")
    assert cli_loops["total_net_area"] is None
    assert cli_loops["total_net_area_unavailable_reason"] == "mixed_layout_coordinate_systems"
    assert cli_loops["total_linear_length"] is None
    assert cli_loops["total_linear_length_unavailable_reason"] == "not_computed_in_loops_mode"


def test_6_27_loops_scale_exact_parity_and_measure_scale_field() -> None:
    """#6.27: measure --scale 7 and measure --loops --scale 7 agree bit-for-bit and emit measure_scale."""
    dwg = PUBLIC_DWGS / "map-of-uae.dwg"
    assert dwg.exists()
    m_stats = _run_json("measure", str(dwg), "--scale", "7", "--json")
    m_loops = _run_json("measure", str(dwg), "--loops", "--scale", "7", "--limit", "0", "--no-vertices", "--json")
    assert m_stats["total_net_area"] == m_loops["total_net_area"]
    assert m_stats["measure_scale"] == 7.0
    assert m_loops["measure_scale"] == 7.0


def test_6_28_virtual_room_exposes_gross_area_and_holes(tmp_path: Path) -> None:
    """#6.28: VirtualRoom reports gross_area_cad and subtracted holes so vertices - holes == area_cad."""
    dxf = tmp_path / "room_with_core_and_column.dxf"
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4  # mm
    msp = doc.modelspace()

    def add_rect(layer: str, x0: float, y0: float, x1: float, y1: float) -> None:
        msp.add_lwpolyline([(x0, y0), (x1, y0), (x1, y1), (x0, y1)], close=True, dxfattribs={"layer": layer})

    # Outer 10m x 10m double-line wall office
    add_rect("WALL", 0, 0, 10000, 10000)
    add_rect("WALL", -200, -200, 10200, 10200)
    # Disconnected interior double-line core
    add_rect("WALL", 4000, 4000, 7000, 7000)
    add_rect("WALL", 3800, 3800, 7200, 7200)
    # 4-line interior column
    for a, b in [((1500, 1500), (2100, 1500)), ((2100, 1500), (2100, 2100)), ((2100, 2100), (1500, 2100)), ((1500, 2100), (1500, 1500))]:
        msp.add_line(a, b, dxfattribs={"layer": "S-COL"})
    msp.add_text("OFFICE", dxfattribs={"height": 300, "insert": (1500, 8000), "layer": "TEXT"})
    msp.add_text("STORAGE", dxfattribs={"height": 300, "insert": (4500, 4800), "layer": "TEXT"})
    doc.saveas(dxf)

    out = _run_json("audit", str(dxf), "--domain", "aec", "--no-rotate", "--json")
    rooms = out["aec"]["virtual_rooms"]
    office = next(r for r in rooms if r.get("name") == "OFFICE")
    assert office["subtracted_islands"] >= 2
    assert office["gross_area_cad"] > office["area_cad"]
    assert len(office["holes"]) >= 2

    def shoelace(pts: list[list[float]]) -> float:
        s = 0.0
        n = len(pts)
        for i in range(n):
            x0, y0 = pts[i]
            x1, y1 = pts[(i + 1) % n]
            s += x0 * y1 - x1 * y0
        return abs(s) * 0.5

    outer_a = shoelace(office["vertices"])
    holes_a = sum(shoelace(h) for h in office["holes"])
    assert abs(outer_a - office["gross_area_cad"]) < 10.0
    assert abs((outer_a - holes_a) - office["area_cad"]) < 100.0
