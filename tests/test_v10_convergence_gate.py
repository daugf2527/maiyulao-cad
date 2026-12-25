# -*- coding: utf-8 -*-
"""CI-ready convergence gate tests for maiyulao-cad v10.0 architectural guarantees."""

from __future__ import annotations

import inspect as py_inspect
import json
import math
import os
import shutil
import subprocess
from pathlib import Path
from unittest import mock

import pytest

ezdxf = pytest.importorskip("ezdxf")

REPO_ROOT = Path(__file__).resolve().parent.parent
RUST_BIN = Path(
    os.environ.get("MAIYULAO_CAD_BIN")
    or os.environ.get("CAD_BIN")
    or os.environ.get("CADPEEK_CLI_BIN")
    or shutil.which("maiyulao-cad")
    or str(REPO_ROOT / "rust" / "cadpeek_rs" / "target" / "release" / "maiyulao-cad")
)


def _run_cli(*args: str, timeout: int = 30) -> dict:
    if not RUST_BIN.is_file():
        pytest.skip(f"maiyulao-cad CLI binary not found at {RUST_BIN}")
    proc = subprocess.run(
        [str(RUST_BIN), *args],
        capture_output=True,
        text=True,
        timeout=timeout,
    )
    assert proc.returncode == 0, f"CLI failed ({proc.returncode}): {proc.stderr}\n{proc.stdout}"
    return json.loads(proc.stdout)


def _build_multi_layout_and_subview_dxf(path: Path) -> Path:
    doc = ezdxf.new("R2010")
    doc.layers.add("EXCAV_OUTER", color=1)
    doc.layers.add("CENTERLINE", color=3)
    msp = doc.modelspace()

    # Outer drawing border frame: 2000 x 1400
    msp.add_lwpolyline(
        [(0, 0), (2000, 0), (2000, 1400), (0, 1400)],
        close=True,
        dxfattribs={"layer": "FRAME"},
    )

    # Sub-view 1 (left cluster): closed rectangle + internal lines + boundary line + linear dim
    msp.add_lwpolyline([(100, 200), (600, 200), (600, 700), (100, 700)], close=True, dxfattribs={"layer": "EXCAV_OUTER"})
    msp.add_line((100, 450), (600, 450), dxfattribs={"layer": "EXCAV_OUTER"})
    msp.add_circle((350, 450), radius=80, dxfattribs={"layer": "EXCAV_OUTER"})
    msp.add_line((945, 200), (945, 700), dxfattribs={"layer": "CENTERLINE"})
    dim = msp.add_linear_dim(base=(520, 780), p1=(100, 400), p2=(945, 400))
    dim.render()

    # Sub-view 2 (right cluster): isolated tunnel profile + internal ribs + title
    msp.add_lwpolyline([(1200, 300), (1700, 300), (1700, 800), (1200, 800)], close=True)
    msp.add_line((1200, 550), (1700, 550))
    msp.add_circle((1450, 550), radius=90)
    msp.add_text("A-A 断面图 1:50", dxfattribs={"insert": (1320, 900), "height": 28})
    msp.add_line((1310, 892), (1600, 892))

    # Layout1 & Layout2 extra content
    l1 = doc.layouts.get("Layout1")
    l1.add_text("LAYOUT1_UNIQUE_NOTE", dxfattribs={"insert": (50, 50), "height": 10})
    l1.add_lwpolyline([(10, 10), (110, 10), (110, 60), (10, 60)], close=True)

    l2 = doc.layouts.new("Layout2")
    l2.add_text("LAYOUT2_UNIQUE_NOTE", dxfattribs={"insert": (80, 80), "height": 10})

    doc.saveas(str(path))
    return path


def test_v10_dim_anchors_sub_views_and_layout_all_e2e(tmp_path: Path):
    dxf_p = _build_multi_layout_and_subview_dxf(tmp_path / "v10_multi.dxf")

    ins_all = _run_cli("inspect", str(dxf_p), "--layout", "all", "--full", "--json")
    ins = ins_all.get("inspect", ins_all)
    assert ins.get("multi_layout") is True
    assert ins.get("active_layout") == "all"
    assert ins.get("layout_count", 0) >= 3
    assert "layouts_data" not in ins
    assert "text_rows" not in ins and "entity_rows" not in ins
    layouts = ins.get("layouts_inspected", [])
    assert len(layouts) >= 3
    all_texts = [t["text"] for lay in layouts for t in lay.get("texts", [])]
    assert any("LAYOUT1_UNIQUE_NOTE" in t for t in all_texts), f"missing Layout1 under --layout all: {all_texts}"
    assert any("LAYOUT2_UNIQUE_NOTE" in t for t in all_texts), f"missing Layout2 under --layout all: {all_texts}"

    dims = [d for lay in layouts for d in lay.get("dims", [])]
    assert len(dims) >= 1
    d0 = dims[0]
    assert d0.get("dim_type") is not None
    assert d0.get("defpoint1") is not None and d0.get("defpoint2") is not None
    assert d0.get("direction") is not None
    assert d0.get("dimlfac") is not None
    targets = d0.get("bound_targets", [])
    assert any(bt.get("layer") in ("EXCAV_OUTER", "CENTERLINE") for bt in targets), f"missing dim bound_targets: {targets}"

    # Verify query, measure, audit accept --layout all cleanly
    q_all = _run_cli("query", str(dxf_p), "--text", "LAYOUT", "--layout", "all", "--json")
    assert q_all.get("hit_count", len(q_all.get("hits", []))) >= 2

    m_all = _run_cli("measure", str(dxf_p), "--layout", "all", "--json")
    assert m_all.get("total_net_area") is None
    assert m_all.get("total_net_area_unavailable_reason") == "mixed_layout_coordinate_systems"
    model_row = next(
        r for r in m_all.get("layouts_data", []) if r.get("active_layout", "").lower() == "model"
    )
    assert model_row.get("total_net_area", 0.0) >= 499_999.0

    a_all = _run_cli("audit", str(dxf_p), "--layout", "all", "--json")
    assert a_all.get("ok") is True

    # Frame & sub-view decoupling
    frames_obj = layouts[0].get("frames", {})
    frame_rows = frames_obj.get("frames", []) if isinstance(frames_obj, dict) else frames_obj
    if frame_rows:
        assert any("dims_count" in f and "sub_views" in f for f in frame_rows)


def test_v10_rotated_grid_table_cgcs2000_and_schematic_regime(tmp_path: Path):
    # 1. Rotated 22.5-deg grid table
    rot_dxf = tmp_path / "rotated_table.dxf"
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    theta = math.radians(22.5)
    ct, st = math.cos(theta), math.sin(theta)

    def rpt(lx: float, ly: float) -> tuple[float, float]:
        return (5000.0 + lx * ct - ly * st, 2000.0 + lx * st + ly * ct)

    for y in (0.0, 60.0, 120.0):
        msp.add_line(rpt(0.0, y), rpt(240.0, y))
    for x in (0.0, 120.0, 240.0):
        msp.add_line(rpt(x, 0.0), rpt(x, 120.0))
    for label, lx, ly in [("PART", 60.0, 90.0), ("MAT", 180.0, 90.0), ("SHAFT", 60.0, 30.0), ("45", 180.0, 30.0)]:
        msp.add_text(label, dxfattribs={"insert": rpt(lx, ly), "height": 10.0})
    doc.saveas(str(rot_dxf))

    ins_rot = _run_cli("inspect", str(rot_dxf), "--json")
    gts = ins_rot.get("inspect", ins_rot).get("grid_tables", [])
    assert any(
        t.get("row_count") == 2
        and t.get("col_count") == 2
        and any("SHAFT" in r and "45" in r for r in t.get("rows", []))
        and abs((t.get("angle_deg") or 0.0) - 22.5) < 0.5
        for t in gts
    ), f"expected 22.5-deg rotated grid_table, got {gts}"

    # 2. CGCS2000 mega-coordinate closed-loop area precision (10m x 10m at X=2.25e7, Y=3.51e6)
    cgcs_dxf = tmp_path / "cgcs2000.dxf"
    cdoc = ezdxf.new("R2010")
    cmsp = cdoc.modelspace()
    ox, oy = 22_500_123.456, 3_512_789.123
    cmsp.add_lwpolyline([(ox, oy), (ox + 10.0, oy), (ox + 10.0, oy + 10.0), (ox, oy + 10.0)], close=True)
    cdoc.saveas(str(cgcs_dxf))
    loops = _run_cli("measure", str(cgcs_dxf), "--loops", "--json")
    assert loops.get("total_net_area", 0.0) == pytest.approx(100.0, abs=1e-4)

    # 3. Schematic process diagram dim override suppression in audit
    sch_dxf = tmp_path / "schematic.dxf"
    sdoc = ezdxf.new("R2010")
    smsp = sdoc.modelspace()
    smsp.add_text("施工开挖支护程序示意图", dxfattribs={"insert": (100, 300), "height": 20})
    sdim = smsp.add_linear_dim(base=(50, 120), p1=(0, 100), p2=(100, 100), text="开挖循环进尺3.0～4.0m")
    sdim.render()
    sdoc.saveas(str(sch_dxf))
    aud = _run_cli("audit", str(sch_dxf), "--json")
    assert aud.get("drawing_regime") == "schematic_or_diagram"
    assert len(aud.get("schematic_dim_notes", [])) >= 1


def test_thin_python_wrapper_and_mcp_and_adversarial_gates(tmp_path: Path):
    import cadpeek

    # 1. Verify legacy Python modules are physically purged and __init__.py <= 180 lines
    pkg_dir = Path(cadpeek.__file__).resolve().parent
    py_files = sorted(p.name for p in pkg_dir.glob("*.py"))
    assert py_files == ["__init__.py"], f"Legacy Python modules remain: {py_files}"
    assert len((pkg_dir / "__init__.py").read_text(encoding="utf-8").splitlines()) <= 180

    # 2. Verify thin PyO3 wrapper covers core verbs end-to-end
    dxf_p = _build_multi_layout_and_subview_dxf(tmp_path / "sdk_cov.dxf")
    ins = cadpeek.inspect_cad(dxf_p)
    assert ins["active_layout"] and ins["bbox"] is not None
    out_jpg = tmp_path / "sdk_render.jpg"
    cadpeek.crop_cad(dxf_p, out_jpg)
    assert out_jpg.is_file() and out_jpg.stat().st_size > 1000
    st_scaled = cadpeek.stats_drawing(dxf_p, unit="mm", scale=100.0)
    assert (st_scaled.get("total_net_area_m2") or 0.0) > 0.0

    # 3. Verify native `maiyulao-cad mcp` stdio defaults to compiler (`cad_eval`) and `--profile core` exposes 7 legacy tools
    if RUST_BIN.is_file():
        req = (
            '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2024-11-05","capabilities":{},"clientInfo":{"name":"test","version":"1"}}}\n'
            '{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}\n'
        )
        proc_default = subprocess.run([str(RUST_BIN), "mcp"], input=req, capture_output=True, text=True, timeout=15)
        assert proc_default.returncode == 0, proc_default.stderr
        default_lines = [json.loads(line) for line in proc_default.stdout.strip().splitlines() if line.strip()]
        default_tools = [t["name"] for t in default_lines[1]["result"]["tools"]]
        assert default_tools == ["cad_eval"]

        proc = subprocess.run([str(RUST_BIN), "mcp", "--profile", "core"], input=req, capture_output=True, text=True, timeout=15)
        assert proc.returncode == 0, proc.stderr
        lines = [json.loads(line) for line in proc.stdout.strip().splitlines() if line.strip()]
        tools = [t["name"] for t in lines[1]["result"]["tools"]]
        assert len(tools) == 7 and "cad_inspect" in tools and "cad_measure" in tools

    # 4. Adversarial: --unit mm --scale 100 scaling check
    m_doc = ezdxf.new("R2010")
    m_doc.modelspace().add_lwpolyline([(0, 0), (1000, 0), (1000, 1000), (0, 1000)], close=True)
    m_p = tmp_path / "unit_scale.dxf"
    m_doc.saveas(str(m_p))
    m_unscaled = _run_cli("measure", str(m_p), "--unit", "mm", "--json")
    m_scaled = _run_cli("measure", str(m_p), "--unit", "mm", "--scale", "100", "--json")
    assert m_unscaled["total_net_area_m2"] == pytest.approx(1.0, rel=1e-4)
    assert m_scaled["total_net_area_m2"] == pytest.approx(10_000.0, rel=1e-4)

    # 5. Adversarial: diff detects HATCH pattern/geometry change
    def _make_hatch(out_p: Path, pat: str, xmax: float) -> Path:
        hd = ezdxf.new("R2010")
        h = hd.modelspace().add_hatch(color=1)
        h.paths.add_polyline_path([(0, 0), (xmax, 0), (xmax, 20), (0, 20)], is_closed=True)
        h.set_pattern_fill(pat, scale=1.0)
        hd.saveas(str(out_p))
        return out_p

    ha = _make_hatch(tmp_path / "ha.dxf", "ANSI31", 40.0)
    hb = _make_hatch(tmp_path / "hb.dxf", "ANSI37", 40.0)
    hdiff = _run_cli("diff", str(ha), str(hb), "--json")
    assert any(c.get("entity_type") == "HATCH" for c in hdiff.get("changes", [])), f"HATCH diff missed: {hdiff}"

    # 6. Adversarial: 3-row English title block without TITLE label -> drawing_title is None, grid preserved
    tb_doc = ezdxf.new("R2010")
    tb_msp = tb_doc.modelspace()
    tb_msp.add_lwpolyline([(0, 0), (840, 0), (840, 594), (0, 594)], close=True)
    for y in (0, 30, 60, 90):
        tb_msp.add_line((600, y), (840, y))
    for x in (600, 720, 840):
        tb_msp.add_line((x, 0), (x, 90))
    for txt, xy in [
        ("ACME BUILD CORP", (660, 75)),
        ("BRIDGE PIER SECTION", (780, 75)),
        ("DATE", (660, 45)),
        ("2026-12", (780, 45)),
        ("SCALE", (660, 15)),
        ("1:50", (780, 15)),
    ]:
        tb_msp.add_text(txt, dxfattribs={"insert": xy, "height": 5})
    tb_p = tmp_path / "unlabeled_tb.dxf"
    tb_doc.saveas(str(tb_p))
    tb_ins_raw = _run_cli("inspect", str(tb_p), "--json")
    tb_ins = tb_ins_raw.get("inspect", tb_ins_raw)
    tb_block = tb_ins.get("title_block") or {}
    assert tb_block.get("drawing_title") is None, f"Must not guess unlabeled title: {tb_block}"
    assert tb_block.get("date") == "2026-12" and tb_block.get("scale") == "1:50"
    assert len(tb_block.get("raw_rows", [])) >= 3 and len(tb_block.get("grid", [])) >= 3

    # 7. Adversarial: 35-deg rotated sparse frame is NOT clipped by smart bbox
    rot35 = ezdxf.new("R2010")
    r_msp = rot35.modelspace()
    a35 = math.radians(35.0)
    c35, s35 = math.cos(a35), math.sin(a35)
    pts35 = [
        (x * c35 - y * s35, x * s35 + y * c35)
        for x, y in [(0.0, 0.0), (1000.0, 0.0), (1000.0, 700.0), (0.0, 700.0)]
    ]
    r_msp.add_lwpolyline(pts35, close=True)
    for i in range(6):
        lx, ly = 100.0 + i * 120.0, 150.0 + i * 60.0
        r_msp.add_circle((lx * c35 - ly * s35, lx * s35 + ly * c35), radius=8.0)
    rot35_p = tmp_path / "rot35.dxf"
    rot35.saveas(str(rot35_p))
    r35_raw = _run_cli("inspect", str(rot35_p), "--json")
    r35_ins = r35_raw.get("inspect", r35_raw)
    bb35 = r35_ins["bbox"]
    exp_w = abs(1000.0 * c35) + abs(700.0 * s35)
    exp_h = abs(1000.0 * s35) + abs(700.0 * c35)
    assert bb35["width"] >= exp_w * 0.95 and bb35["height"] >= exp_h * 0.95, f"35-deg sparse frame clipped: {bb35}"


def test_v10_real_title_block_35deg_attrib_audit_schematic_and_mline(tmp_path: Path):
    import cadpeek

    # 1. Real public xref_office/title-block.dwg geometry rotated 35 deg with --no-rotate
    tb_dwg = REPO_ROOT / "tests" / "fixtures" / "public_dwgs" / "xref_office" / "title-block.dwg"
    q_real = cadpeek.query_entities(tb_dwg, include_points=True, limit=5000, auto_rotate=False)
    a35 = math.radians(35.0)
    c35, s35 = math.cos(a35), math.sin(a35)

    def r35(x: float, y: float) -> tuple[float, float]:
        return (x * c35 - y * s35, x * s35 + y * c35)

    rdoc = ezdxf.new("R2010")
    rmsp = rdoc.modelspace()
    rxs: list[float] = []
    rys: list[float] = []
    for ent in q_real.get("entities") or []:
        pts = ent.get("points") or []
        et = ent.get("etype") or ""
        if len(pts) >= 2 and et in ("LINE", "LWPOLYLINE", "POLYLINE"):
            rpts = [r35(p[0], p[1]) for p in pts]
            for rx, ry in rpts:
                rxs.append(rx)
                rys.append(ry)
            rmsp.add_lwpolyline(rpts, close=bool(ent.get("closed")))
        elif et in ("TEXT", "MTEXT") and ent.get("text"):
            bb = ent.get("bbox") or [0, 0, 0, 0]
            rx, ry = r35(0.5 * (bb[0] + bb[2]), 0.5 * (bb[1] + bb[3]))
            rxs.append(rx)
            rys.append(ry)
            rmsp.add_text(str(ent["text"]), dxfattribs={"insert": (rx, ry), "height": 3.0, "rotation": 35.0})
    assert len(rxs) >= 10
    real_rot35_p = tmp_path / "real_title_block_rot35.dxf"
    rdoc.saveas(str(real_rot35_p))
    real_rot_ins = _run_cli("inspect", str(real_rot35_p), "--no-rotate", "--json")
    rbb = (real_rot_ins.get("inspect", real_rot_ins))["bbox"]
    exp_rw = max(rxs) - min(rxs)
    exp_rh = max(rys) - min(rys)
    assert rbb["width"] == pytest.approx(exp_rw, rel=0.05)
    assert rbb["height"] == pytest.approx(exp_rh, rel=0.05)

    # 2. ATTRIB value change in diff & *U canonical block aggregation
    def _make_attrib_blk(p: Path, tag_val: str) -> Path:
        ad = ezdxf.new("R2010")
        blk = ad.blocks.new(name="VALVE_TAG")
        blk.add_circle((0, 0), radius=10)
        blk.add_attdef("CODE", (0, -2), dxfattribs={"height": 3})
        ins = ad.modelspace().add_blockref("VALVE_TAG", (100, 100))
        ins.add_attrib("CODE", tag_val, (100, 98), dxfattribs={"height": 3})
        ad.saveas(str(p))
        return p

    da = _make_attrib_blk(tmp_path / "att_a.dxf", "V-101")
    db = _make_attrib_blk(tmp_path / "att_b.dxf", "V-202")
    adiff = _run_cli("diff", str(da), str(db), "--json")
    assert len(adiff.get("changes", [])) >= 1, f"ATTRIB diff missed: {adiff}"

    # 3. 2m x 2m small structure area check (removed .max(5.0) clamp) & numeric tamper inside *示意图*
    tamper_p = tmp_path / "8#开挖程序示意图.dxf"
    tdoc = ezdxf.new("R2010")
    tmsp = tdoc.modelspace()
    tmsp.add_lwpolyline([(0, 0), (2, 0), (2, 2), (0, 2)], close=True)
    tmsp.add_text("建筑面积: 4.0m2", dxfattribs={"insert": (0.2, 1.0), "height": 0.3})
    # Neither overridden dimension calibrates the drawing. Supply independent units.
    tmsp.add_text("本图尺寸单位为米", dxfattribs={"insert": (0, 8), "height": 0.3})
    td1 = tmsp.add_linear_dim(base=(0, 3), p1=(0, 2), p2=(40.7, 2), text="支护滞后10～15m")
    td1.render()
    td2 = tmsp.add_linear_dim(base=(0, 6), p1=(0, 4), p2=(845, 4), text="950")
    td2.render()
    tdoc.saveas(str(tamper_p))
    taud = _run_cli("audit", str(tamper_p), "--json")
    assert any(a.get("shown") == "950" and a.get("anomaly_class") == "numeric_scale_mismatch" for a in taud.get("dim_anomalies", [])), taud
    assert any(c.get("status") == "match" and abs(c.get("matched_loop_area_m2", 0.0) - 4.0) < 0.05 for c in taud.get("area_checks", [])), taud

    # 4. MLINE non-zero linear length in measure + query
    ml_p = tmp_path / "mline.dxf"
    mdoc = ezdxf.new("R2010")
    mmsp = mdoc.modelspace()
    mmsp.add_mline([(0, 0), (100, 0), (100, 50)])
    mdoc.saveas(str(ml_p))
    m_meas = _run_cli("measure", str(ml_p), "--json")
    assert float(m_meas.get("total_linear_length") or 0.0) > 100.0, f"MLINE length zeroed: {m_meas}"


def test_v10_slim_cursor_pagination_and_lexicon_free_design_notes(tmp_path: Path):
    # 1. Lexicon-free paragraph clustering ("【施工特别规定】" with 4 left-aligned lines, zero "说明"/"NOTES")
    note_p = tmp_path / "no_lexicon_notes.dxf"
    ndoc = ezdxf.new("R2010")
    nmsp = ndoc.modelspace()
    lines = [
        "【施工特别规定】",
        "1. 开挖前应复测围岩地质与地下水动态。",
        "2. 初喷厚度不得小于设计要求且及时封闭掌子面。",
        "3. 各作业班组必须落实量测预警联动机制。",
    ]
    for idx, line in enumerate(lines):
        nmsp.add_text(line, dxfattribs={"insert": (50.0, 200.0 - idx * 8.0), "height": 5.0})
    # Plus extra entities so we can test query --offset / --limit cursor pagination
    for i in range(12):
        nmsp.add_line((300.0 + i * 10.0, 0.0), (300.0 + i * 10.0, 40.0))
    ndoc.saveas(str(note_p))

    ins_wrap = _run_cli("inspect", str(note_p), "--json")
    ins = ins_wrap["inspect"]
    assert "text_rows" not in ins
    assert "entity_rows" not in ins
    notes = ins.get("design_notes", [])
    assert any("【施工特别规定】" in n.get("text", "") and n.get("line_count", 0) >= 4 for n in notes), (
        f"Lexicon-free 4-line paragraph missed in design_notes: {notes}"
    )

    # 2. Query --offset cursor pagination completeness
    p1 = _run_cli("query", str(note_p), "--type", "LINE", "--offset", "0", "--limit", "5", "--json")
    p2 = _run_cli("query", str(note_p), "--type", "LINE", "--offset", "5", "--limit", "5", "--json")
    p3 = _run_cli("query", str(note_p), "--type", "LINE", "--offset", "10", "--limit", "5", "--json")
    assert p1["total"] == p2["total"] == p3["total"] == 12
    assert p1["offset"] == 0 and p1["returned"] == 5 and p1["truncated"] is True and p1["next_offset"] == 5
    assert p2["offset"] == 5 and p2["returned"] == 5 and p2["truncated"] is True and p2["next_offset"] == 10
    assert p3["offset"] == 10 and p3["returned"] == 2 and p3["truncated"] is False and p3["next_offset"] is None
    h1 = {e["handle_hex"] for e in p1["entities"]}
    h2 = {e["handle_hex"] for e in p2["entities"]}
    h3 = {e["handle_hex"] for e in p3["entities"]}
    assert h1.isdisjoint(h2) and h2.isdisjoint(h3) and len(h1 | h2 | h3) == 12


def test_multilayout_pages_share_order_and_keep_layout_sources(tmp_path: Path):
    doc = ezdxf.new("R2010", units=4)
    for layer in ("KEEP", "EXTRA", "OTHER"):
        doc.layers.add(layer)
    block = doc.blocks.new("REPEAT")
    block.add_line((0, 0), (1, 1))
    spaces = [doc.modelspace(), doc.layout("Layout1"), doc.layouts.new("Layout2")]
    for index, space in enumerate(spaces):
        for col, layer in enumerate(("KEEP", "OTHER", "EXTRA")):
            space.add_blockref("REPEAT", (col * 10, index * 10), dxfattribs={"layer": layer})
        space.add_circle((50, 50), index + 1)
        space.add_text(f"tag-{index}", dxfattribs={"insert": (10, 5)})
    path = tmp_path / "instances.dxf"
    doc.saveas(path)
    common = (str(path), "--layout", "all", "--json")
    calls = []

    def check(verb, flags, options, field, expected_count):
        full = _run_cli(verb, *common, *flags, "--limit", "0")
        rows = full[field]
        assert full["total"] == len(rows) == expected_count
        assert {r["layout"] for r in rows} == {"Model", "Layout1", "Layout2"}
        for offset, limit in [(0, 1), (1, 3), (4, 2), (2, 0), (99, 3)]:
            page = _run_cli(verb, *common, *flags, "--limit", str(limit), "--offset", str(offset))
            expected = rows[offset:offset + limit if limit else None]
            end = min(offset, len(rows)) + len(expected)
            assert page[field] == expected
            if "text" in options:
                assert page["hits"] == expected
                assert (page["hit_count"], page["returned_hits"]) == (expected_count, len(expected))
            assert (page["total"], page["offset"], page["returned"]) == (
                expected_count, min(offset, expected_count), len(expected))
            assert page["truncated"] == (end < expected_count)
            assert page["next_offset"] == (end if end < expected_count else None)
            calls.append((verb, dict(options, limit=limit, offset=offset), page, field))
        return rows

    flags = ("--instances", "--layer", "keep,EXTRA")
    options = dict(instances=True, layers=["keep", "EXTRA"])
    rows = check("query", flags, options, "instances", 6)
    assert check("measure", flags, options, "instances", 6) == rows
    assert all(r["layer"] in {"KEEP", "EXTRA"} for r in rows)
    check("query", ("--type", "LINE", "--include-points"),
          dict(types=["LINE"], include_points=True), "entities", 9)
    check("query", ("--text", "^TAG-", "--regex"),
          dict(text="^TAG-", regex=True), "entities", 3)
    loops = _run_cli("measure", *common, "--loops", "--no-vertices", "--limit", "1")
    assert len(loops["layouts_data"]) == 3
    for layout in loops["layouts_data"]:
        one = _run_cli("measure", str(path), "--layout", layout["active_layout"], "--json",
                       "--loops", "--no-vertices", "--limit", "1")
        assert layout["loops"] == one["loops"] and len(layout["loops"]) == 1
        assert layout["loops"][0]["vertices"] == []
    calls.append(("measure", dict(loops=True, no_vertices=True, limit=1), loops, "layouts_data"))
    requests = [json.dumps({"jsonrpc": "2.0", "id": i, "method": "tools/call",
                            "params": {"name": "cad_" + verb, "arguments": dict(
                                opts, file=str(path), layout="all")}})
                for i, (verb, opts, _, _) in enumerate(calls, 1)]
    result = subprocess.run([str(RUST_BIN), "mcp"], input="\n".join(requests) + "\n",
                            text=True, capture_output=True, timeout=60, check=True)
    messages = [json.loads(s) for s in result.stdout.splitlines()]
    assert len(messages) == len(requests)
    replies = {r["id"]: r["result"] for r in messages}
    for i, (_, _, expected, field) in enumerate(calls, 1):
        reply = replies[i]
        assert not reply.get("isError"), reply
        page = json.loads(reply["content"][0]["text"])
        assert page[field] == expected[field]
        for name in ("layout_count", "total", "offset", "returned", "next_offset", "truncated"):
            if name in expected:
                assert page[name] == expected[name]


def test_multilayout_reports_input_loss_after_page_fills(tmp_path: Path):
    path = tmp_path / "layout_status.dxf"
    doc = ezdxf.new("R2010")
    block = doc.blocks.new("A")
    block.add_line((1, 0), (0, 1))
    block.add_text("TAG", dxfattribs={"height": 1})
    doc.modelspace().add_blockref("A", (0, 0))
    cycle = doc.blocks.new("RECURSIVE")
    cycle.add_blockref("RECURSIVE", (0, 0))
    doc.layout().add_blockref("RECURSIVE", (0, 0))
    doc.add_xref_def("unavailable.dxf", "MISSING")
    doc.layout().add_blockref("MISSING", (0, 0))
    doc.saveas(path)
    requests, pages = [], []
    for verb, flags, opts in [
        ("query", ("--type", "LINE"), dict(types=["LINE"])),
        ("query", ("--text", "TAG"), dict(text="TAG")),
        ("query", ("--instances",), dict(instances=True)),
        ("measure", ("--instances",), dict(instances=True)),
    ]:
        def read(layout, offset=0, *, verb=verb, flags=flags):
            return _run_cli(verb, str(path), "--json", "--layout", layout, *flags,
                            "--limit", "1", "--offset", str(offset))

        assert not read("Model")["degraded"]
        paper = read("Layout1", 99)
        assert paper["truncated"] and paper["degraded"] and paper["next_offset"] is None
        assert any("missing_xrefs" in r for r in paper["degraded_reasons"])
        for offset in (0, 99):
            page = read("all", offset)
            assert page["truncated"] and page["degraded"]
            assert page["degraded_reasons"] == paper["degraded_reasons"]
            assert page["next_offset"] == (1 if offset == 0 and opts.get("instances") else None)
            issues = [d for d in page["layout_diagnostics"] if d["degraded_reasons"]]
            assert len(issues) == 1
            issue = issues[0]
            assert issue["layout"] == "Layout1" and issue["scene_truncated"]
            assert issue["cycle_refs_count"] == 1 and issue["missing_xrefs_count"] == 1
            assert issue["degraded_reasons"] == paper["degraded_reasons"]
            requests.append(json.dumps({"jsonrpc": "2.0", "id": len(pages), "method": "tools/call",
                                        "params": {"name": "cad_" + verb, "arguments": dict(
                                            opts, file=str(path), layout="all", offset=offset, limit=1)}}))
            pages.append(page)
    proc = subprocess.run([str(RUST_BIN), "mcp"], input="\n".join(requests) + "\n",
                          text=True, capture_output=True, timeout=30, check=True)
    replies = {r["id"]: r["result"] for r in map(json.loads, proc.stdout.splitlines())}
    assert len(replies) == len(pages)
    for idx, expected in enumerate(pages):
        reply = replies[idx]
        assert not reply.get("isError"), reply
        actual = json.loads(reply["content"][0]["text"])
        for key in ("layout_diagnostics", "truncated", "next_offset", "degraded", "degraded_reasons"):
            assert actual[key] == expected[key]


def test_v10_bbox_containment_filtered_search_any_text_and_mcp_measure_offset(tmp_path: Path):
    # 1. Outer A3 border [0,0,420,297] (area=124740) enclosing inner [200,140,220,160] (area=400)
    #    and empty window [20,20,80,80]. Small --bbox must NEVER pull enclosing outer border.
    box_dxf = tmp_path / "enclosing_a3_and_filters.dxf"
    doc = ezdxf.new("R2010")
    doc.layers.add("LAY_A", color=1)
    doc.layers.add("LAY_B", color=2)
    blk = doc.blocks.new(name="TAG_BLK")
    blk.add_circle((0, 0), radius=5)
    blk.add_attdef("TAG", (0, -1), dxfattribs={"height": 2.5})

    msp = doc.modelspace()
    msp.add_lwpolyline([(0, 0), (420, 0), (420, 297), (0, 297)], close=True, dxfattribs={"layer": "BORDER"})
    msp.add_lwpolyline([(200, 140), (220, 140), (220, 160), (200, 160)], close=True, dxfattribs={"layer": "ROOM"})

    # Deliberately insert in ascending Y order (bottom -> top) to verify (y desc, x asc) normalization
    msp.add_text("剖面底层标签", dxfattribs={"insert": (50, 25), "height": 5.0, "layer": "LAY_A"})
    ins1 = msp.add_blockref("TAG_BLK", (300, 100), dxfattribs={"layer": "LAY_B"})
    ins1.add_attrib("TAG", "设备块属性剖面", (300, 102), dxfattribs={"height": 4.0, "layer": "LAY_B"})
    ins2 = msp.add_blockref("TAG_BLK", (350, 110), dxfattribs={"layer": "LAY_B"})
    ins2.add_attrib("TAG", "阀门号V2", (350, 112), dxfattribs={"height": 4.0, "layer": "LAY_B"})
    msp.add_mtext("顶部剖面大样说明", dxfattribs={"insert": (50, 260), "char_height": 5.0, "layer": "LAY_A"})
    msp.add_line((10, 10), (15, 10), dxfattribs={"layer": "LAY_A"})
    doc.saveas(str(box_dxf))

    # 1a. Empty sub-bbox inside A3 border must yield 0.0 (never 124740.0) across measure / loops / audit
    m_empty = _run_cli("measure", str(box_dxf), "--bbox", "20,20,80,80", "--json")
    assert m_empty.get("total_closed_area", 0.0) < 1e-6
    assert m_empty.get("total_net_area", 0.0) < 1e-6

    l_empty = _run_cli("measure", str(box_dxf), "--loops", "--bbox", "20,20,80,80", "--json")
    assert l_empty.get("total_net_area", 0.0) < 1e-6 and l_empty.get("total", 0) == 0

    a_empty = _run_cli("audit", str(box_dxf), "--bbox", "20,20,80,80", "--json")
    assert a_empty.get("total_net_area_cad", 0.0) < 1e-6 and a_empty.get("loops_total", 0) == 0

    # 1b. Tight sub-bbox around inner [200,140,220,160] yields 400.0 (NOT 124740.0)
    m_inner = _run_cli("measure", str(box_dxf), "--bbox", "190,130,230,170", "--json")
    assert m_inner.get("total_net_area") == pytest.approx(400.0, rel=1e-3)
    l_inner = _run_cli("measure", str(box_dxf), "--loops", "--bbox", "190,130,230,170", "--json")
    assert l_inner.get("total_net_area") == pytest.approx(400.0, rel=1e-3) and l_inner.get("total") == 1
    a_inner = _run_cli("audit", str(box_dxf), "--bbox", "190,130,230,170", "--json")
    assert a_inner.get("total_net_area_cad") == pytest.approx(400.0, rel=1e-3) and a_inner.get("loops_total") == 1

    # 2. query --text respects --layer / --bbox / --type (previously silently ignored!)
    q_none = _run_cli("query", str(box_dxf), "--text", "剖面", "--layer", "NON_EXISTENT_LAYER_XYZ", "--json")
    assert q_none["hit_count"] == 0 and q_none["hits"] == []

    q_lay_a = _run_cli("query", str(box_dxf), "--text", "剖面", "--layer", "LAY_A", "--json")
    assert q_lay_a["hit_count"] == 2
    assert all(h["layer"] == "LAY_A" for h in q_lay_a["hits"])

    q_top_box = _run_cli("query", str(box_dxf), "--text", "剖面", "--bbox", "0,200,420,297", "--json")
    assert q_top_box["hit_count"] == 1
    assert "顶部剖面大样说明" in q_top_box["hits"][0]["text"]

    q_mtext_only = _run_cli("query", str(box_dxf), "--text", "剖面", "--type", "MTEXT", "--json")
    assert q_mtext_only["hit_count"] == 1 and "顶部剖面大样说明" in q_mtext_only["hits"][0]["text"]

    # 3. query --type ANY_TEXT matches inspect.texts spatial sort (y desc, x asc) with lossless pagination
    ins_full = _run_cli("inspect", str(box_dxf), "--full", "--json")["inspect"]
    ins_texts = [t["text"] for t in ins_full["texts"]]

    q_any = _run_cli("query", str(box_dxf), "--type", "ANY_TEXT", "--offset", "0", "--limit", "50", "--json")
    assert all(e["etype"] != "LINE" for e in q_any["entities"])
    q_texts = [e["text"] for e in q_any["entities"] if e.get("text")]
    assert q_texts == ins_texts, f"sort mismatch: query={q_texts} vs inspect={ins_texts}"

    # Paginate 1 item at a time and confirm zero skipped items vs full ANY_TEXT query
    paged_texts = []
    off = 0
    while True:
        page = _run_cli("query", str(box_dxf), "--type", "ANY_TEXT", "--offset", str(off), "--limit", "1", "--json")
        paged_texts.extend(e["text"] for e in page["entities"] if e.get("text"))
        if not page["truncated"]:
            break
        off = page["next_offset"]
    assert paged_texts == q_texts

    # 4. MCP cad_query(text+bbox+layers) and cad_measure(instances=true, offset=1, limit=1)
    if RUST_BIN.is_file():
        mcp_reqs = "\n".join([
            json.dumps({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
            json.dumps({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
                "name": "cad_query",
                "arguments": {"file": str(box_dxf), "text": "剖面", "layers": ["LAY_A"], "bbox": [0, 0, 420, 100]}
            }}),
            json.dumps({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {
                "name": "cad_measure",
                "arguments": {"file": str(box_dxf), "instances": True, "offset": 1, "limit": 1}
            }}),
        ]) + "\n"
        proc = subprocess.run([str(RUST_BIN), "mcp", "--profile", "core"], input=mcp_reqs, capture_output=True, text=True, timeout=30)
        assert proc.returncode == 0, proc.stderr
        resps = [json.loads(line) for line in proc.stdout.strip().splitlines() if line.strip()]
        assert len(resps) == 3

        by_id = {r["id"]: r for r in resps}
        assert set(by_id.keys()) == {1, 2, 3}

        tools = {t["name"]: t for t in by_id[1]["result"]["tools"]}
        assert "ANY_TEXT" in tools["cad_query"]["inputSchema"]["properties"]["types"]["description"]
        assert "offset" in tools["cad_measure"]["inputSchema"]["properties"]

        q_body = json.loads(by_id[2]["result"]["content"][0]["text"])
        assert q_body["hit_count"] == 1 and "剖面底层标签" in q_body["hits"][0]["text"]

        m_body = json.loads(by_id[3]["result"]["content"][0]["text"])
        assert m_body["total"] == 2 and m_body["offset"] == 1 and m_body["returned"] == 1

