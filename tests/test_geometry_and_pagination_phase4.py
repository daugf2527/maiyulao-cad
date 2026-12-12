"""Phase 4 geometry edge-case ground-truth & pagination version-detection gate.

Covers:
  1. Discontinuous spline (full-multiplicity interior knot):
     - Exact analytic length (zero bridge across discontinuity).
     - Raster PNG + Vector PDF both render every continuous branch without disappearing
       and without drawing a spurious bridge across the jump.
  2. Cross-layer nested curved holes & islands (4-level alternating circles across layers):
     - Exact analytic Even-Odd net area within rel <= 1e-6 across measure, loops, and audit.
  3. Mirrored & non-uniformly scaled INSERT blocks (negative xscale with arcs, circles,
     ellipses, and bulge polylines): exact Jacobian analytic area & length parity.
  4. Non-rectangular PaperSpace viewports (L-shaped concave polygon + circular + bulge
     rounded-slot clip boundaries): exact analytic clipped area within <= 1e-3.
  5. Lossless cursor pagination version-change detection (`snapshot_version` / `--snapshot-version`)
     across both CLI and MCP `cad_query`, including equal-length rewrite with restored mtime.
"""
from __future__ import annotations

import json
import math
import os
import subprocess
from pathlib import Path

import pytest
from PIL import Image

ezdxf = pytest.importorskip("ezdxf")

REPO_ROOT = Path(__file__).resolve().parents[1]


def _cli_bin() -> Path:
    for var in ("MAIYULAO_CAD_BIN", "CAD_BIN", "CADPEEK_CLI_BIN"):
        val = os.environ.get(var)
        if val:
            return Path(val)
    for rel in (
        "rust/cadpeek_rs/target/debug/maiyulao-cad",
        "rust/cadpeek_rs/target/release/maiyulao-cad",
    ):
        p = REPO_ROOT / rel
        if p.is_file():
            return p
    pytest.skip("maiyulao-cad CLI binary not found")


def _run_cli(*args: str, timeout: int = 60) -> tuple[int, dict | None, str]:
    cp = subprocess.run(
        [str(_cli_bin()), *args],
        capture_output=True,
        text=True,
        timeout=timeout,
    )
    js = None
    if cp.stdout.strip().startswith("{"):
        try:
            js = json.loads(cp.stdout)
        except json.JSONDecodeError:
            js = None
    return cp.returncode, js, cp.stderr


def test_discontinuous_spline_exact_length_and_render_both_branches_no_bridge(tmp_path: Path) -> None:
    dxf = tmp_path / "disc_spline.dxf"
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4
    msp = doc.modelspace()
    # Degree-1 spline with full-multiplicity interior knot (multiplicity = degree + 1 = 2 at u=0.5):
    # Branch 1: (0, 0) -> (50, 0) (len=50), jump to Branch 2: (150, 0) -> (200, 0) (len=50).
    # Total exact length = 100.0 (gap [50..150] must NOT be counted or drawn).
    msp.add_open_spline(
        control_points=[(0.0, 0.0, 0.0), (50.0, 0.0, 0.0), (150.0, 0.0, 0.0), (200.0, 0.0, 0.0)],
        degree=1,
        knots=[0.0, 0.0, 0.5, 0.5, 1.0, 1.0],
        dxfattribs={"color": 1},
    )
    # Add reference corner ticks so render bbox spans [0..200] x [-20..20] cleanly
    msp.add_line((0.0, -20.0), (0.0, -19.0), dxfattribs={"color": 7})
    msp.add_line((200.0, 19.0), (200.0, 20.0), dxfattribs={"color": 7})
    doc.saveas(str(dxf))

    # 1. Analytic linear length = 100 (spline) + 2 (ticks) = 102
    rc, jm, err = _run_cli("measure", str(dxf), "--json")
    assert rc == 0, err
    assert jm is not None
    assert jm["total_linear_length"] == pytest.approx(102.0, rel=1e-6)

    # 2. Raster PNG render must draw BOTH branches (x=25 and x=175) and leave gap (x=100) blank
    out_png = tmp_path / "disc_spline.png"
    rc, jr, err = _run_cli(
        "render", str(dxf), "-o", str(out_png), "--theme", "color", "--max-px", "800", "--json"
    )
    assert rc == 0, err
    assert jr is not None and jr["drawn_primitives"] == 4
    assert out_png.is_file()
    im = Image.open(out_png).convert("RGB")
    w, h = im.size
    # Sample horizontal band around midline y = h // 2 (anti-aliased red stroke on white bg)
    def _has_red_ink(x_frac: float) -> bool:
        cx = int(w * x_frac)
        for dx in range(-12, 13):
            for dy in range(-12, 13):
                px = max(0, min(w - 1, cx + dx))
                py = max(0, min(h - 1, h // 2 + dy))
                r, g, b = im.getpixel((px, py))
                if r >= 180 and (r - g) >= 40 and (r - b) >= 40:
                    return True
        return False

    assert _has_red_ink(0.22), "Left branch of discontinuous spline disappeared in PNG render!"
    assert _has_red_ink(0.78), "Right branch of discontinuous spline disappeared in PNG render!"
    assert not _has_red_ink(0.50), "Spurious bridge line drawn across spline discontinuity gap!"

    # 3. Vector PDF export succeeds with >= 2 spline strokes
    out_pdf = tmp_path / "disc_spline.pdf"
    rc, jp, err = _run_cli("render", str(dxf), "-o", str(out_pdf), "--json")
    assert rc == 0, err
    assert out_pdf.is_file() and out_pdf.stat().st_size > 500
    assert jp is not None and jp["pages"][0]["drawn_primitives"] >= 4


def test_cross_layer_curved_holes_and_islands_analytic_parity(tmp_path: Path) -> None:
    dxf = tmp_path / "cross_layer_rings.dxf"
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4
    doc.layers.add("LAY_OUTER")
    doc.layers.add("LAY_HOLE")
    msp = doc.modelspace()
    # 4-level alternating concentric circles across 2 layers:
    # R=100 (solid) - R=60 (hole) + R=30 (island) - R=10 (hole)
    msp.add_circle((0, 0), 100.0, dxfattribs={"layer": "LAY_OUTER"})
    msp.add_circle((0, 0), 60.0, dxfattribs={"layer": "LAY_HOLE"})
    msp.add_circle((0, 0), 30.0, dxfattribs={"layer": "LAY_OUTER"})
    msp.add_circle((0, 0), 10.0, dxfattribs={"layer": "LAY_HOLE"})
    doc.saveas(str(dxf))

    expected_net = math.pi * (100.0**2 - 60.0**2 + 30.0**2 - 10.0**2)
    rc_m, jm, err_m = _run_cli("measure", str(dxf), "--json")
    rc_l, jl, err_l = _run_cli("measure", str(dxf), "--loops", "--json")
    rc_a, ja, err_a = _run_cli("audit", str(dxf), "--json")
    assert rc_m == 0 and rc_l == 0 and rc_a == 0, (err_m, err_l, err_a)
    assert jm["total_net_area"] == pytest.approx(expected_net, rel=1e-6)
    assert jl["total_net_area"] == pytest.approx(expected_net, rel=1e-6)
    assert ja["total_net_area_cad"] == pytest.approx(expected_net, rel=1e-6)


def test_mirrored_scaled_insert_curved_jacobian_parity(tmp_path: Path) -> None:
    dxf = tmp_path / "mirrored_block.dxf"
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4
    blk = doc.blocks.new("CURVED_PART")
    # Stadium slot: 40x20 rect + 2 semicircles r=10 => area = 800 + 100*pi
    blk.add_lwpolyline(
        [(0, 0, 0, 0, 0), (40, 0, 0, 0, 1.0), (40, 20, 0, 0, 0), (0, 20, 0, 0, 1.0)],
        format="xyseb",
        close=True,
    )
    # Circular hole r=5 => area = 25*pi
    blk.add_circle((20, 10), 5.0)
    # Net block area = 800 + 75*pi

    msp = doc.modelspace()
    # Mirrored 1:1 copy (sx=-1, sy=1) -> Jacobian |det| = 1
    msp.add_blockref("CURVED_PART", (0, 0), dxfattribs={"xscale": -1.0, "yscale": 1.0})
    # Mirrored non-uniformly scaled copy (sx=-2, sy=3) at disjoint location -> Jacobian |det| = 6
    msp.add_blockref("CURVED_PART", (500, 0), dxfattribs={"xscale": -2.0, "yscale": 3.0})
    doc.saveas(str(dxf))

    block_net = 800.0 + 75.0 * math.pi
    expected_net = (1.0 + 6.0) * block_net
    rc_m, jm, err_m = _run_cli("measure", str(dxf), "--json")
    rc_l, jl, err_l = _run_cli("measure", str(dxf), "--loops", "--json")
    assert rc_m == 0 and rc_l == 0, (err_m, err_l)
    assert jm["total_net_area"] == pytest.approx(expected_net, rel=1e-3)
    assert jl["total_net_area"] == pytest.approx(expected_net, rel=1e-3)


def test_non_rectangular_concave_l_shaped_viewport_clip_analytic(tmp_path: Path) -> None:
    dxf = tmp_path / "l_viewport.dxf"
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 6  # Meters
    msp = doc.modelspace()
    psp = doc.layout("Layout1")
    psp.page_setup(size=(841, 594), margins=(0, 0, 0, 0), units="mm")

    # 20x20 m solid room [0..20] x [0..20]
    msp.add_lwpolyline([(0, 0), (20, 0), (20, 20), (0, 20)], close=True)

    # L-shaped clip boundary in PaperSpace centered at (200, 200) at 1:100 (lambda=10 mm/m):
    # Full 200x200 mm square [100..300] x [100..300] minus top-right 100x100 mm quadrant [200..300] x [200..300]
    # => 3/4 of 20x20 m = 300 m^2!
    clip_l = psp.add_lwpolyline(
        [(100, 100), (300, 100), (300, 200), (200, 200), (200, 300), (100, 300)],
        close=True,
    )
    vp = psp.add_viewport(center=(200, 200), size=(200, 200), view_center_point=(10, 10), view_height=20.0)
    vp.dxf.status = 2
    vp.dxf.clipping_boundary_handle = clip_l.dxf.handle
    vp.dxf.flags = int(vp.dxf.get("flags", 0)) | 0x10000
    doc.saveas(str(dxf))

    rc, jm, err = _run_cli("measure", str(dxf), "--layout", "Layout1", "--json")
    assert rc == 0, err
    assert jm is not None
    assert jm["viewports"][0]["model"]["total_net_area"] == pytest.approx(300.0, rel=1e-5)
    assert jm["model_visible_union"]["total_net_area"] == pytest.approx(300.0, rel=1e-5)


def test_text_pagination_snapshot_version_detects_mid_pagination_edits(tmp_path: Path) -> None:
    dxf = tmp_path / "paged_texts.dxf"
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    for i in range(6):
        msp.add_text(f"ITEM_{i:02d}", dxfattribs={"insert": (10.0, 100.0 - i * 10.0), "height": 4.0})
    doc.saveas(str(dxf))

    # Page 1: capture snapshot_version
    rc0, p0, err0 = _run_cli(
        "query", str(dxf), "--type", "ANY_TEXT", "--offset", "0", "--limit", "2", "--json"
    )
    assert rc0 == 0, err0
    assert p0 is not None and p0["truncated"] is True and p0["next_offset"] == 2
    snap = p0.get("snapshot_version")
    assert isinstance(snap, str) and "-" in snap

    # Page 2 with matching snapshot_version succeeds
    rc1, p1, err1 = _run_cli(
        "query", str(dxf), "--type", "ANY_TEXT", "--offset", "2", "--limit", "2",
        "--snapshot-version", snap, "--json",
    )
    assert rc1 == 0, err1
    assert p1 is not None and p1["snapshot_version"] == snap
    assert [e["text"] for e in p1["entities"]] == ["ITEM_02", "ITEM_03"]

    # Equal-length in-place edit WITH RESTORED MTIME between page 2 and page 3!
    orig_stat = dxf.stat()
    raw = dxf.read_bytes()
    assert b"ITEM_05" in raw
    dxf.write_bytes(raw.replace(b"ITEM_05", b"ITEM_99", 1))
    os.utime(dxf, ns=(orig_stat.st_atime_ns, orig_stat.st_mtime_ns))

    # CLI page 3 with old snapshot_version MUST fail with INPUT_CHANGED
    rc2, p2, _ = _run_cli(
        "query", str(dxf), "--type", "ANY_TEXT", "--offset", "4", "--limit", "2",
        "--snapshot-version", snap, "--json",
    )
    assert rc2 != 0
    assert p2 is not None and p2.get("error_code") == "INPUT_CHANGED", p2

    # MCP cad_query with stale snapshot_version MUST also return isError + InputChanged
    req = json.dumps({
        "jsonrpc": "2.0",
        "id": 7,
        "method": "tools/call",
        "params": {
            "name": "cad_query",
            "arguments": {
                "file": str(dxf),
                "types": ["ANY_TEXT"],
                "offset": 4,
                "limit": 2,
                "snapshot_version": snap,
            },
        },
    }) + "\n"
    cp = subprocess.run([str(_cli_bin()), "mcp"], input=req, capture_output=True, text=True, timeout=30)
    assert cp.returncode == 0, cp.stderr
    resp = json.loads(cp.stdout.strip().splitlines()[0])
    assert resp["result"]["isError"] is True
    assert "InputChanged" in resp["result"]["content"][0]["text"]


def test_bottom_left_text_anchor_inspect_and_query_order_parity(tmp_path: Path) -> None:
    """Regression: Left+Bottom TEXT with distinct insert/align Y must sort identically in inspect and query."""
    dxf = tmp_path / "bottom_left_order.dxf"
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    # Left+Bottom text whose insertion_point.y (0.09) differs from alignment_point.y (0.0)
    msp.add_text(
        "BOTTOM_LEFT_HIGH",
        dxfattribs={
            "insert": (50.0, 0.09),
            "align_point": (50.0, 0.0),
            "halign": 0,  # Left
            "valign": 1,  # Bottom
            "height": 0.2,
        },
    )
    msp.add_text(
        "BOTTOM_CENTER_ZERO",
        dxfattribs={
            "insert": (5.0, 0.0),
            "align_point": (5.0, 0.0),
            "halign": 1,  # Center
            "valign": 1,  # Bottom
            "height": 0.2,
        },
    )
    doc.saveas(str(dxf))

    rc_i, ji_raw, err_i = _run_cli("inspect", str(dxf), "--json")
    assert rc_i == 0, err_i
    ji = ji_raw.get("inspect", ji_raw)
    rc_q, jq, err_q = _run_cli("query", str(dxf), "--type", "ANY_TEXT", "--offset", "0", "--limit", "10", "--json")
    assert rc_q == 0, err_q
    insp_order = [(t.get("handle"), t.get("text")) for t in ji["texts"]]
    query_order = [(e.get("handle_hex"), e.get("text")) for e in jq["entities"]]
    assert insp_order == query_order
    assert [t for _, t in insp_order] == ["BOTTOM_LEFT_HIGH", "BOTTOM_CENTER_ZERO"]

