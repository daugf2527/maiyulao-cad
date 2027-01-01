# -*- coding: utf-8 -*-
"""P0/P1 + First-Principles v4 Runtime Audit Gate (G01-G24, A01-A13, R1-R8, P0-P8, W3/W4).

Every assertion verifies an analytic solution, CAD protocol invariant, or independent oracle —
never a snapshot copied from current tool output. Missing local fixtures FAIL explicitly
(marked `needs_local_fixture`) rather than silently passing or skipping.
"""

from __future__ import annotations

import io
import json
import math
import os
import re
import shutil
import subprocess
import sys
import time
import zipfile
from pathlib import Path

import pytest

ezdxf = pytest.importorskip("ezdxf")
from ezdxf.math import Matrix44
Image = pytest.importorskip("PIL.Image")

REPO_ROOT = Path(__file__).resolve().parent.parent
PUB_DWGS = REPO_ROOT / "tests" / "fixtures" / "public_dwgs"


def _resolve_cli_bin() -> Path:
    env_bin = os.environ.get("MAIYULAO_CAD_BIN")
    if env_bin and Path(env_bin).is_file():
        return Path(env_bin)
    local_rel = REPO_ROOT / "rust" / "cadpeek_rs" / "target" / "release" / "maiyulao-cad"
    if local_rel.is_file():
        return local_rel
    local_dbg = REPO_ROOT / "rust" / "cadpeek_rs" / "target" / "debug" / "maiyulao-cad"
    if local_dbg.is_file():
        return local_dbg
    which_bin = shutil.which("maiyulao-cad")
    if which_bin:
        return Path(which_bin)
    pytest.fail("maiyulao-cad CLI binary not found (build release binary before running audit gate)")


def _run_cli(*args: object, timeout: int = 60) -> tuple[int, str, str, dict | None]:
    bin_path = _resolve_cli_bin()
    p = subprocess.run(
        [str(bin_path), *map(str, args)],
        capture_output=True,
        text=True,
        timeout=timeout,
    )
    js = None
    try:
        js = json.loads(p.stdout)
    except Exception:
        pass
    return p.returncode, p.stdout, p.stderr, js


def _rpc(proc: subprocess.Popen, mid: int, method: str, params: dict) -> dict:
    assert proc.stdin is not None and proc.stdout is not None
    proc.stdin.write(
        json.dumps({"jsonrpc": "2.0", "id": mid, "method": method, "params": params}) + "\n"
    )
    proc.stdin.flush()
    return json.loads(proc.stdout.readline())


def _rel_err(a: float, b: float) -> float:
    return abs(a - b) / max(abs(b), 1e-300)


def _new_doc(units: int = 4):
    d = ezdxf.new("R2018", setup=True)
    d.header["$INSUNITS"] = units
    return d


def _make_tb_dxf(path: Path, title_txt: str, scale_txt: str, date_txt: str) -> None:
    doc = ezdxf.new("R2007")
    msp = doc.modelspace()
    for x0, y0, x1, y1 in [
        (0, 0, 841, 0),
        (841, 0, 841, 594),
        (841, 594, 0, 594),
        (0, 594, 0, 0),
        (600, 0, 841, 0),
        (600, 25, 841, 25),
        (600, 50, 841, 50),
        (600, 75, 841, 75),
        (600, 100, 841, 100),
        (600, 0, 600, 100),
        (670, 0, 670, 50),
        (670, 75, 670, 100),
        (755, 0, 755, 25),
        (795, 0, 795, 25),
        (841, 0, 841, 100),
    ]:
        msp.add_line((x0, y0), (x1, y1))
    for x, y, h, s in [
        (605, 83, 3.5, "设计单位"),
        (680, 83, 4.0, "华东水利勘测设计研究院"),
        (610, 58, 7.0, title_txt),
        (605, 33, 3.5, "DWG NO"),
        (680, 33, 3.5, "EL-PA-101"),
        (605, 8, 3.5, "SCALE"),
        (680, 8, 3.5, scale_txt),
        (760, 8, 3.5, "DATE"),
        (800, 8, 3.5, date_txt),
    ]:
        msp.add_text(s, dxfattribs={"insert": (x, y), "height": h})
    doc.saveas(str(path))


def _make_room_doc(units: int, side: float, dims: dict, set_text: str | None = None):
    d = _new_doc(units)
    m = d.modelspace()
    m.add_lwpolyline([(0, 0), (side, 0), (side, side), (0, side)], close=True)
    off = side * 0.1
    for p1, p2, base, ang in [
        ((0, 0), (side, 0), (0, -off), 0),
        ((0, 0), (0, side), (-off, 0), 90),
        ((0, side), (side, side), (0, side + off), 0),
    ]:
        kw = dict(dims)
        txt = kw.pop("text", "<>")
        dim = m.add_linear_dim(
            base=base, p1=p1, p2=p2, angle=ang, dimstyle="Standard", text=txt, override=kw
        )
        dim.render()
        if set_text is not None:
            blk = d.blocks.get(dim.dimension.dxf.geometry)
            for e in blk:
                if e.dxftype() == "MTEXT":
                    e.text = set_text
    return d


# ===========================================================================
# Part 1: Hardened G01-G24 Gates (loopholes closed per fix_plan_v4 W0)
# ===========================================================================


def test_g01_annotate_lossless_or_explicit_refusal_code(tmp_path: Path) -> None:
    in_dwg = tmp_path / "g01_in.dwg"
    out_dwg = tmp_path / "g01_out.dwg"
    strict_dwg = tmp_path / "g01_strict.dwg"
    shutil.copy2(PUB_DWGS / "sample_AC1015.dwg", in_dwg)
    rc_s, _, _, s_js = _run_cli(
        "annotate", in_dwg, "-o", strict_dwg, "--note", "10,10,GATE_NOTE", "--strict-lossless", "--json"
    )
    if rc_s != 0:
        err_code = (s_js or {}).get("error_code") or (s_js or {}).get("code")
        assert err_code == "LOSSY_WRITE_REFUSED", f"unexpected strict refusal payload: {s_js}"
    rc, _, _, a_js = _run_cli(
        "annotate", in_dwg, "-o", out_dwg, "--note", "10,10,GATE_NOTE", "--json"
    )
    assert rc == 0 and out_dwg.is_file(), f"default non-strict annotate failed: {a_js}"
    if (a_js or {}).get("degraded") is False:
        omitted = (a_js or {}).get("omitted_arch_records", -1)
        _, _, _, aft = _run_cli("inspect", out_dwg, "--json")
        ver_after = ((aft or {}).get("inspect", {}).get("probe") or {}).get("version_code")
        assert omitted == 0 and ver_after == "AC1015", (
            f"lossy DWG mutation: omitted={omitted}, ver={ver_after}"
        )


def test_g02_mcp_cache_invalidates_on_in_place_edit_and_mtime_change(tmp_path: Path) -> None:
    bin_path = _resolve_cli_bin()
    doc = ezdxf.new("R2007")
    msp = doc.modelspace()
    for i in range(450):
        msp.add_line((i, 0), (i, 10))
    msp.add_text("TOKEN_OLD_1111", dxfattribs={"insert": (50, 50), "height": 5.0})
    for i in range(1800):
        msp.add_line((i, 20), (i, 30))
    p = tmp_path / "g02_cache.dxf"
    doc.saveas(str(p))
    raw = p.read_bytes()

    proc = subprocess.Popen(
        [str(bin_path), "mcp", "--workspace", str(tmp_path)],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    code = f'const d = cad.open({json.dumps(p.name)}, {{layout: "Model", auto_rotate: false}}); return d.texts().map(t => t.text);'
    try:
        _rpc(
            proc,
            1,
            "initialize",
            {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "gate", "version": "1"},
            },
        )
        _rpc(proc, 2, "tools/call", {"name": "cad_eval", "arguments": {"code": code}})
        p.write_bytes(raw.replace(b"TOKEN_OLD_1111", b"TOKEN_NEW_9999"))
        os.utime(p, (time.time() + 20.0, time.time() + 20.0))
        resp = _rpc(proc, 3, "tools/call", {"name": "cad_eval", "arguments": {"code": code}})
    finally:
        proc.terminate()
        proc.wait(timeout=5)
    payload = json.loads(resp["result"]["content"][0]["text"])
    assert payload["result"] == ["TOKEN_NEW_9999"]


def test_g03_ole_xlsx_maps_sheet_names_via_workbook_rels(tmp_path: Path) -> None:
    wb_xml = b'''<?xml version="1.0" encoding="UTF-8"?>
<workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships">
  <sheets>
    <sheet name="SummaryTab" sheetId="2" r:id="rId2"/>
    <sheet name="DetailTab" sheetId="1" r:id="rId1"/>
  </sheets>
</workbook>'''
    rels_xml = b'''<?xml version="1.0" encoding="UTF-8"?>
<Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">
  <Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/>
  <Relationship Id="rId2" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet2.xml"/>
</Relationships>'''
    s1_xml = b'<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>REAL_DETAIL_DATA</t></is></c></row></sheetData></worksheet>'
    s2_xml = b'<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData><row r="1"><c r="A1" t="inlineStr"><is><t>REAL_SUMMARY_DATA</t></is></c></row></sheetData></worksheet>'
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as zf:
        zf.writestr("xl/workbook.xml", wb_xml)
        zf.writestr("xl/_rels/workbook.xml.rels", rels_xml)
        zf.writestr("xl/worksheets/sheet1.xml", s1_xml)
        zf.writestr("xl/worksheets/sheet2.xml", s2_xml)
    xb = buf.getvalue()
    hx = xb.hex().upper()
    ole_lines = [
        "0", "SECTION", "2", "HEADER", "9", "$ACADVER", "1", "AC1018", "0", "ENDSEC",
        "0", "SECTION", "2", "ENTITIES", "0", "OLE2FRAME", "5", "50", "8", "0",
        "100", "AcDbEntity", "100", "AcDbOle2Frame", "70", "2", "3", "Excel.Sheet.12",
        "10", "0.0", "20", "100.0", "30", "0.0", "11", "200.0", "21", "0.0", "31", "0.0",
        "71", "3", "72", "0", "90", str(len(xb)),
    ]
    for i in range(0, len(hx), 128):
        ole_lines.extend(["310", hx[i : i + 128]])
    ole_lines.extend(["1", "OLE", "0", "ENDSEC", "0", "EOF"])
    p = tmp_path / "g03_ole.dxf"
    p.write_text("\n".join(ole_lines) + "\n", encoding="utf-8")
    _, _, _, js = _run_cli("inspect", p, "--full", "--json")
    ot = {t.get("sheet_name"): t.get("rows") for t in ((js or {}).get("inspect", {}).get("ole_tables") or [])}
    assert ot.get("SummaryTab") == ["REAL_SUMMARY_DATA"]
    assert ot.get("DetailTab") == ["REAL_DETAIL_DATA"]


def test_g04_g05_title_block_prefix_boundary_scale_and_date(tmp_path: Path) -> None:
    p = tmp_path / "g04_tb.dxf"
    _make_tb_dxf(p, "PUBLIC ADDRESS SYSTEM DIAGRAM", "TINA", "12 Sep 2022")
    _, _, _, js = _run_cli("inspect", p, "--full", "--json")
    tb = ((js or {}).get("inspect") or {}).get("title_block") or {}
    flds = tb.get("fields") or {}
    assert flds.get("设计") != "单位"
    assert tb.get("company") == "华东水利勘测设计研究院"
    assert (tb.get("drawing_title_candidate") or {}).get("text") == "PUBLIC ADDRESS SYSTEM DIAGRAM"
    assert tb.get("scale") is None
    assert tb.get("date") == "12 Sep 2022"


def test_g06_upright_title_block_preserved_when_inner_plan_rotated(tmp_path: Path) -> None:
    p = tmp_path / "g06_mixed_rot.dxf"
    _make_tb_dxf(p, "MAIN CANAL ALIGNMENT PLAN", "1:500", "2026-12-10")
    doc = ezdxf.readfile(str(p))
    for k in range(12):
        doc.modelspace().add_text(
            f"CH {k}+000 OBLIQUE RIVER CHANNEL EXCAVATION SLOPE 1:1.5",
            dxfattribs={"insert": (100 + k * 25, 150 + k * 17), "height": 3.5, "rotation": 35.0},
        )
    doc.saveas(str(p))
    _, _, _, js = _run_cli("inspect", p, "--json")
    tb = ((js or {}).get("inspect") or {}).get("title_block") or {}
    assert tb.get("drawing_no") == "EL-PA-101"
    assert (tb.get("drawing_title_candidate") or {}).get("text") == "MAIN CANAL ALIGNMENT PLAN"


def test_g07_meter_scale_tolerance_height_dimensional_homogeneity(tmp_path: Path) -> None:
    p = tmp_path / "g07_tol_m.dxf"
    doc = ezdxf.new("R2000")
    doc.header["$INSUNITS"] = 6
    doc.header["$DIMTXT"] = 0.003
    doc.header["$DIMSCALE"] = 1.0
    doc.modelspace().add_line((0.0, 0.0), (0.1, 0.1))
    doc.saveas(str(p))
    raw = p.read_text(encoding="utf-8")
    idx = raw.index("LINE\n") - 4
    tol_chunk = (
        "  0\nTOLERANCE\n  5\nFE01\n330\n1F\n100\nAcDbEntity\n  8\n0\n"
        "100\nAcDbFcf\n  3\nSTANDARD\n 10\n0.0\n 20\n0.0\n 30\n0.0\n"
        "  1\n{\\Fgdt;j}%%v0.02\n 11\n1.0\n 21\n0.0\n 31\n0.0\n"
    )
    p.write_text(raw[:idx] + tol_chunk + raw[idx:], encoding="utf-8")
    _, _, _, q = _run_cli("query", p, "--type", "TOLERANCE", "--json")
    ents = (q or {}).get("entities") or []
    assert ents and ents[0].get("height", 999.0) <= 0.05


def test_g08_non_geolocated_meter_part_not_guessed_epsg4490(tmp_path: Path) -> None:
    doc = ezdxf.new("R2007")
    doc.header["$INSUNITS"] = 6
    doc.modelspace().add_lwpolyline(
        [(10.0, 20.0), (11.5, 20.0), (11.5, 21.2), (10.0, 21.2)], close=True
    )
    p = tmp_path / "g08_part.dxf"
    doc.saveas(str(p))
    _, _, _, js = _run_cli("render", p, "--tiles", "-o", tmp_path / "tiles08", "--max-zoom", "1", "--json")
    assert (js or {}).get("epsg") is None
    assert (js or {}).get("mode") != "geo_xyz"


def test_g09_audit_accepts_equal_pitch_and_exact_architectural_regime(tmp_path: Path) -> None:
    doc = ezdxf.new("R2007")
    dim = doc.modelspace().add_linear_dim(base=(0, 200), p1=(0, 0), p2=(2000, 0), text="4x500=2000")
    dim.render()
    p = tmp_path / "g09_pitch.dxf"
    doc.saveas(str(p))
    _, _, _, aud = _run_cli("audit", p, "--json")
    high_anoms = [a for a in ((aud or {}).get("dim_anomalies") or []) if a.get("severity") == "high"]
    assert len(high_anoms) == 0

    _, _, _, aud_arch = _run_cli("audit", PUB_DWGS / "architectural_example-imperial.dwg", "--json")
    # W0 hardened: assert the concrete regime, not merely != schematic_or_diagram
    assert (aud_arch or {}).get("drawing_regime") == "multi_scale_detail"


def test_g10_xref_insbase_aligns_across_query_and_render(tmp_path: Path) -> None:
    x_ch = tmp_path / "g10_base.dxf"
    dc = ezdxf.new("R2007")
    dc.header["$INSBASE"] = (5000.0, 3000.0, 0.0)
    dc.modelspace().add_circle((5050.0, 3050.0), radius=10.0)
    dc.saveas(str(x_ch))

    x_ho = tmp_path / "g10_host.dxf"
    dh = ezdxf.new("R2007")
    dh.add_xref_def(filename="g10_base.dxf", name="XBASE")
    dh.modelspace().add_blockref("XBASE", (0.0, 0.0))
    dh.saveas(str(x_ho))

    _, _, _, q = _run_cli("query", x_ho, "--json")
    _, _, _, r = _run_cli("render", x_ho, "-o", tmp_path / "g10.jpg", "--json")
    qbb = ((q or {}).get("entities") or [{}])[0].get("bbox")
    rbb = (r or {}).get("bbox")
    assert qbb and rbb
    assert abs(qbb[0] - rbb[0]) <= 2.0 and abs(qbb[1] - rbb[1]) <= 2.0


def test_g11_design_notes_mtext_emits_real_visual_bbox(tmp_path: Path) -> None:
    doc = ezdxf.new("R2007")
    doc.modelspace().add_mtext(
        "设计说明：\\P1. 图中尺寸均以毫米计。\\P2. 混凝土强度等级为C30。\\P3. 钢筋保护层厚度40mm。",
        dxfattribs={"char_height": 3.5, "width": 180.0, "insert": (50.0, 300.0)},
    )
    p = tmp_path / "g11_notes.dxf"
    doc.saveas(str(p))
    _, _, _, js = _run_cli("inspect", p, "--full", "--json")
    dns = ((js or {}).get("inspect") or {}).get("design_notes") or []
    assert dns
    bb = dns[0].get("bbox")
    assert (bb[2] - bb[0]) > 10.0 and (bb[3] - bb[1]) > 5.0


def test_g12_diff_detects_internal_spline_warp_and_ignores_winding(tmp_path: Path) -> None:
    ds1 = ezdxf.new("R2007")
    ds1.modelspace().add_open_spline([(0, 0), (20, 95), (80, 5), (100, 100)], degree=3)
    ps1 = tmp_path / "g12_sp1.dxf"
    ds1.saveas(str(ps1))
    ds2 = ezdxf.new("R2007")
    ds2.modelspace().add_open_spline([(0, 0), (20, 5), (80, 95), (100, 100)], degree=3)
    ps2 = tmp_path / "g12_sp2.dxf"
    ds2.saveas(str(ps2))
    _, _, _, df_sp = _run_cli("diff", ps1, ps2, "--json")
    assert len((df_sp or {}).get("changes") or []) >= 1

    dw1 = ezdxf.new("R2007")
    dw1.modelspace().add_lwpolyline([(0, 0), (100, 0), (100, 60), (0, 60)], close=True)
    pw1 = tmp_path / "g12_cw.dxf"
    dw1.saveas(str(pw1))
    dw2 = ezdxf.new("R2007")
    dw2.modelspace().add_lwpolyline([(0, 0), (0, 60), (100, 60), (100, 0)], close=True)
    pw2 = tmp_path / "g12_ccw.dxf"
    dw2.saveas(str(pw2))
    _, _, _, df_wd = _run_cli("diff", pw1, pw2, "--json")
    assert len((df_wd or {}).get("changes") or []) == 0


def test_g13_closed_bulge_circle_greens_theorem_area_accuracy(tmp_path: Path) -> None:
    doc = ezdxf.new("R2007")
    doc.modelspace().add_lwpolyline([(-100.0, 0.0, 0, 0, 1.0), (100.0, 0.0, 0, 0, 1.0)], close=True)
    p = tmp_path / "g13_circle.dxf"
    doc.saveas(str(p))
    _, _, _, m = _run_cli("measure", p, "--json")
    exact = math.pi * 10000.0
    meas = (m or {}).get("total_net_area") or 0.0
    assert _rel_err(meas, exact) <= 1e-6


def test_g14_elongated_frames_and_ac1018_sab_3dsolid_parity(tmp_path: Path) -> None:
    doc = ezdxf.new("R2007")
    btk = doc.blocks.new(name="TK_ROAD_LONG")
    btk.add_lwpolyline([(0, 0), (2500, 0), (2500, 594), (0, 594)], close=True)
    doc.modelspace().add_blockref("TK_ROAD_LONG", (0, 0))
    doc.modelspace().add_blockref("TK_ROAD_LONG", (2600, 0))
    p = tmp_path / "g14_long.dxf"
    doc.saveas(str(p))
    _, _, _, js = _run_cli("inspect", p, "--json")
    assert (((js or {}).get("inspect") or {}).get("frames") or {}).get("frame_count") == 2

    # Battle 2 + Stage 0: Binary SAB 3DSOLIDs in AC1018+ are now natively parsed via
    # `acadrust::entities::acis::AcisData::parse` + `SatWriter` -> `explode()` without degradation.
    _, _, _, i18 = _run_cli("inspect", PUB_DWGS / "sample_AC1018.dwg", "--json")
    ins18 = (i18 or {}).get("inspect") or {}
    reasons18 = ins18.get("degraded_reasons") or []
    assert not any("acis_sab_3dsolid_unexploded" in r for r in reasons18), (
        f"Binary SAB 3DSOLIDs should decode cleanly without acis_sab_3dsolid_unexploded: reasons={reasons18}"
    )
    assert int(ins18.get("visible_entities") or 0) >= 160

    _, _, _, q15 = _run_cli("query", PUB_DWGS / "sample_AC1015.dwg", "--limit", "50000", "--json")
    _, _, _, q18 = _run_cli("query", PUB_DWGS / "sample_AC1018.dwg", "--limit", "50000", "--json")
    len15_non3d = sum(
        float(e.get("length") or 0.0)
        for e in ((q15 or {}).get("entities") or [])
        if e.get("etype") not in ("3DSOLID", "REGION", "BODY")
    )
    len18_non3d = sum(
        float(e.get("length") or 0.0)
        for e in ((q18 or {}).get("entities") or [])
        if e.get("etype") not in ("3DSOLID", "REGION", "BODY")
    )
    assert abs(len15_non3d - len18_non3d) <= 1e-3 * max(len15_non3d, 1.0), (
        f"non-3DSOLID length diverged: AC1015={len15_non3d} vs AC1018={len18_non3d}"
    )


def test_g15_tri_surface_contract_parity(tmp_path: Path) -> None:
    import cadpeek

    bin_path = _resolve_cli_bin()
    _, _, _, m_cli = _run_cli("measure", PUB_DWGS / "lineweights.dwg", "--json")
    assert (m_cli or {}).get("ok") is True
    assert cadpeek.inspect(PUB_DWGS / "lineweights.dwg").get("ok") is True

    dm = ezdxf.new("R2007")
    dm.modelspace().add_lwpolyline(
        [(0, 0), (100, 0), (100, 100), (0, 100)], close=True, dxfattribs={"color": 1}
    )
    pm = tmp_path / "g15_mono.dxf"
    dm.saveas(str(pm))
    jm = tmp_path / "g15_mono.jpg"
    _run_cli("render", pm, "-o", jm, "--theme", "mono", "--max-px", "300", "--json")
    raw_rgb = Image.open(jm).convert("RGB").tobytes()
    assert not any(
        raw_rgb[i] > 180 and raw_rgb[i + 1] < 80 and raw_rgb[i + 2] < 80
        for i in range(0, len(raw_rgb), 3)
    )

    proc = subprocess.Popen(
        [str(bin_path), "mcp"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    try:
        _rpc(
            proc,
            1,
            "initialize",
            {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": {"name": "gate", "version": "1"},
            },
        )
        resp = _rpc(proc, 2, "tools/list", {})
    finally:
        proc.terminate()
        proc.wait(timeout=5)
    names = {t["name"] for t in resp["result"]["tools"]}
    assert names == {"cad_eval"}


def test_g16_query_text_and_block_predicate_intersection(tmp_path: Path) -> None:
    doc = ezdxf.new("R2007")
    bp = doc.blocks.new(name="PUMP")
    bp.add_text("TARGET_WORD", dxfattribs={"insert": (0, 0), "height": 5})
    bv = doc.blocks.new(name="VALVE")
    bv.add_text("TARGET_WORD", dxfattribs={"insert": (0, 0), "height": 5})
    doc.modelspace().add_blockref("PUMP", (0, 0))
    doc.modelspace().add_blockref("VALVE", (100, 0))
    p = tmp_path / "g16_drop.dxf"
    doc.saveas(str(p))
    rc, _, _, q = _run_cli("query", p, "--text", "TARGET_WORD", "--block", "PUMP", "--json")
    assert rc == 0 and (q or {}).get("total") == 1


def test_g17_upright_border_block_nonzero_base_point_guard(tmp_path: Path) -> None:
    doc = ezdxf.new("R2007")
    msp = doc.modelspace()
    bb = doc.blocks.new(name="STD_BORDER_BP", base_point=(1000.0, 1000.0, 0.0))
    for x0, y0, x1, y1 in [
        (1000, 1000, 1841, 1000),
        (1841, 1000, 1841, 1594),
        (1841, 1594, 1000, 1594),
        (1000, 1594, 1000, 1000),
        (1600, 1000, 1841, 1000),
        (1600, 1025, 1841, 1025),
        (1600, 1050, 1841, 1050),
        (1600, 1075, 1841, 1075),
        (1600, 1100, 1841, 1100),
        (1600, 1000, 1600, 1100),
        (1670, 1000, 1670, 1050),
        (1841, 1000, 1841, 1100),
    ]:
        bb.add_line((x0, y0), (x1, y1))
    for x, y, h, s in [
        (1610, 1058, 7.0, "MAIN CANAL ALIGNMENT PLAN"),
        (1605, 1033, 3.5, "DWG NO"),
        (1680, 1033, 3.5, "EL-PA-101"),
        (1605, 1008, 3.5, "SCALE"),
        (1680, 1008, 3.5, "1:500"),
    ]:
        bb.add_text(s, dxfattribs={"insert": (x, y), "height": h})
    msp.add_blockref("STD_BORDER_BP", (0, 0))
    for k in range(12):
        msp.add_text(
            f"CH {k}+000 OBLIQUE RIVER CHANNEL EXCAVATION SLOPE 1:1.5",
            dxfattribs={"insert": (100 + k * 25, 150 + k * 17), "height": 3.5, "rotation": 35.0},
        )
    p = tmp_path / "g17_bp.dxf"
    doc.saveas(str(p))
    _, _, _, js = _run_cli("inspect", p, "--json")
    tb = ((js or {}).get("inspect") or {}).get("title_block") or {}
    assert tb.get("drawing_no") == "EL-PA-101"
    assert (tb.get("drawing_title_candidate") or {}).get("text") == "MAIN CANAL ALIGNMENT PLAN"


@pytest.mark.needs_local_fixture
def test_g18_native_attrib_attdef_schema_and_pslg_imperial_titleblock(tmp_path: Path) -> None:
    f_na_real = (
        REPO_ROOT
        / ".cache_public_dwgs"
        / "autodesk"
        / "architectural_-_annotation_scaling_and_multileaders.dwg"
    )
    assert f_na_real.is_file(), f"Missing required local fixture (no silent pass): {f_na_real}"
    _, _, _, js_na = _run_cli(
        "inspect", f_na_real, "--layout", "SECTIONS AND DETAILS", "--json"
    )
    tb_na = ((js_na or {}).get("inspect") or {}).get("title_block") or {}
    cand_na = (tb_na.get("drawing_title_candidate") or {}).get("text") or tb_na.get("drawing_title") or ""
    assert "STAIR SECTIONS" in cand_na
    assert "SASKATOON" not in cand_na
    assert tb_na.get("date") and "2003" in tb_na["date"]

    doc = ezdxf.new("R2007")
    msp = doc.modelspace()
    msp.add_lwpolyline([(0, 0), (34, 0), (34, 22), (0, 22)], close=True)
    for x0, y0, x1, y1 in [
        (24, 0, 34, 0),
        (24, 1.4, 34, 1.4),
        (24, 2.2, 34, 2.2),
        (24, 3.0, 34, 3.0),
        (24, 4.8, 34, 4.8),
        (24, 0, 24, 4.8),
        (27, 1.4, 27, 3.0),
        (34, 0, 34, 4.8),
    ]:
        msp.add_line((x0, y0), (x1, y1))
    for x, y, h, s in [
        (25.0, 3.6, 0.24, "STAIR SECTIONS"),
        (24.3, 2.4, 0.10, "Scale:"),
        (27.5, 2.4, 0.12, '3" = 1\'-0"'),
        (24.3, 1.6, 0.10, "date;"),
        (27.5, 1.6, 0.12, "JAN. 2003"),
        (24.3, 1.0, 0.09, "drawing no."),
        (25.0, 0.3, 0.18, "A-05"),
    ]:
        msp.add_text(s, dxfattribs={"insert": (x, y), "height": h})
    p = tmp_path / "g18_na_tb.dxf"
    doc.saveas(str(p))
    _, _, _, js = _run_cli("inspect", p, "--json")
    tb = ((js or {}).get("inspect") or {}).get("title_block") or {}
    assert tb.get("drawing_no") == "A-05"
    assert tb.get("scale") == '3" = 1\'-0"'
    assert tb.get("date") == "JAN. 2003"
    assert (tb.get("drawing_title_candidate") or {}).get("text") == "STAIR SECTIONS"


def test_g19_budget_tokens_prunes_ole_and_syncs_design_note_indices(tmp_path: Path) -> None:
    rows_xml = "".join(
        f'<row r="{r}"><c r="A{r}" t="inlineStr"><is><t>BOQ_ROW_{r:03d}_CONCRETE_AND_REBAR_DESCRIPTION_PAYLOAD</t></is></c></row>'
        for r in range(1, 90)
    )
    s1 = f'<?xml version="1.0" encoding="UTF-8"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>{rows_xml}</sheetData></worksheet>'.encode()
    wb = b'<?xml version="1.0" encoding="UTF-8"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="BOQ" sheetId="1" r:id="rId1"/></sheets></workbook>'
    rels = b'<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>'
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w", zipfile.ZIP_DEFLATED) as zf:
        zf.writestr("xl/workbook.xml", wb)
        zf.writestr("xl/_rels/workbook.xml.rels", rels)
        zf.writestr("xl/worksheets/sheet1.xml", s1)
    xb = buf.getvalue()
    hx = xb.hex().upper()
    lines = [
        "0", "SECTION", "2", "HEADER", "9", "$ACADVER", "1", "AC1018", "0", "ENDSEC",
        "0", "SECTION", "2", "ENTITIES",
        "0", "LWPOLYLINE", "5", "40", "8", "0", "100", "AcDbEntity", "100", "AcDbPolyline", "90", "4", "70", "1",
        "10", "0.0", "20", "0.0", "10", "841.0", "20", "0.0", "10", "841.0", "20", "594.0", "10", "0.0", "20", "594.0",
        "0", "MTEXT", "5", "41", "8", "0", "100", "AcDbEntity", "100", "AcDbMText",
        "10", "40.0", "20", "520.0", "30", "0.0", "40", "3.5", "41", "200.0", "71", "1",
        "1", "NOTES:\\P1. ALL DIMENSIONS IN MM.\\P2. CONCRETE C35.\\P3. COVER 40MM.",
        "0", "OLE2FRAME", "5", "50", "8", "0", "100", "AcDbEntity", "100", "AcDbOle2Frame",
        "70", "2", "3", "Excel.Sheet.12", "10", "300.0", "20", "400.0", "30", "0.0",
        "11", "800.0", "21", "100.0", "31", "0.0", "71", "3", "72", "0", "90", str(len(xb)),
    ]
    for i in range(0, len(hx), 128):
        lines.extend(["310", hx[i : i + 128]])
    lines.extend(["1", "OLE", "0", "ENDSEC", "0", "EOF"])
    p = tmp_path / "g19_ole_budget.dxf"
    p.write_text("\n".join(lines) + "\n", encoding="utf-8")
    _, _, _, js = _run_cli("inspect", p, "--budget-tokens", "400", "--json")
    ins = (js or {}).get("inspect") or {}
    dn_len = len(ins.get("design_notes") or [])
    fr0 = ((ins.get("frames") or {}).get("frames") or [{}])[0]
    dangling = [idx for idx in (fr0.get("design_note_indices") or []) if idx >= dn_len]
    # Preserving the full input path in `retrieval_hints.reload` (#1550) adds the
    # parent directory length relative to the old basename-only hint.
    path_overhead = max(0, len(str(p).encode("utf-8")) - len(p.name.encode("utf-8")))
    compact_bytes = len(json.dumps(ins, ensure_ascii=False).encode("utf-8"))
    assert compact_bytes <= 2400 + path_overhead
    assert dangling == []


def test_g20_local_measure_bbox_calibrates_from_local_dimensions(tmp_path: Path) -> None:
    doc = ezdxf.new("R2007")
    doc.header["$INSUNITS"] = 4
    msp = doc.modelspace()
    msp.add_lwpolyline([(0, 0), (10000, 0), (10000, 8000), (0, 8000)], close=True)
    for base_y, p1, p2 in [
        (-500, (0, 0), (10000, 0)),
        (8500, (0, 8000), (10000, 8000)),
        (-500, (0, 0), (0, 8000)),
    ]:
        dm = msp.add_linear_dim(
            base=(p1[0] - 500, base_y),
            p1=p1,
            p2=p2,
            angle=0 if p1[1] == p2[1] else 90,
            override={"dimlfac": 1.0},
        )
        dm.render()
    msp.add_lwpolyline([(30000, 0), (35000, 0), (35000, 5000), (30000, 5000)], close=True)
    for off_y in (-400, 5400):
        dm = msp.add_linear_dim(
            base=(32500, off_y), p1=(30000, 0), p2=(35000, 0), override={"dimlfac": 0.2}
        )
        dm.render()
    p = tmp_path / "g20_multiscale.dxf"
    doc.saveas(str(p))
    _, _, _, m = _run_cli("measure", p, "--bbox", "-2000,-2000,12000,10000", "--json")
    loc_m2 = (m or {}).get("total_net_area_m2")
    assert loc_m2 is not None and abs(loc_m2 - 80.0) <= 0.5


def test_viewport_filter_preserves_earlier_instances_and_dimensions(tmp_path: Path) -> None:
    doc = ezdxf.new("R2010", setup=True, units=4)
    doc.blocks.new("B").add_line((-5, 0), (5, 0))
    model, paper = doc.modelspace(), doc.layout("Layout1")
    expected = []
    for index, x in enumerate((0, 100, 200)):
        insert = model.add_blockref("B", (x, 0))
        dim = model.add_linear_dim(base=(x, 4), p1=(x - 4, 0), p2=(x + 4, 0),
                                   override={"dimlfac": index + 1.0})
        dim.render()
        if index < 2:
            center = 50 + index * 100
            vp = paper.add_viewport(center=(center, 50), size=(16, 20),
                                    view_center_point=(x, 0), view_height=20)
            vp.dxf.id = vp.dxf.status = index + 2
            expected.append((f"Layout1:VP{index + 2}", insert.dxf.handle, dim.dimension.dxf.handle, center))
    path = tmp_path / "two_views.dxf"
    doc.saveas(path)
    options = ("--layout", "Layout1", "--json")
    rc, _, err, blocks = _run_cli("measure", path, "--instances", *options)
    assert rc == 0 and blocks["total"] == 2, err
    rc, _, err, dims = _run_cli("query", path, "--type", "DIMENSION", *options)
    assert rc == 0 and dims["total"] == 2, err
    for space, handle, dim_handle, center in expected:
        row, = [b for b in blocks["instances"] if b["space"] == space]
        assert row["insert_handle_path"] == [handle]
        assert row["bbox"] == pytest.approx([center - 5, 50, center + 5, 50])
        sample, = [d for d in dims["entities"] if d["space"] == space]
        assert sample["handle_hex"] == dim_handle


def test_g21_paperspace_viewport_bom_clips_out_of_viewport_blocks(tmp_path: Path) -> None:
    doc = ezdxf.new("R2007")
    bd = doc.blocks.new(name="FIRE_DOOR")
    bd.add_lwpolyline([(0, 0), (900, 0), (900, 200), (0, 200)], close=True)
    msp = doc.modelspace()
    msp.add_blockref("FIRE_DOOR", (500, 500))
    for k in range(9):
        msp.add_blockref("FIRE_DOOR", (50000 + k * 5000, 500))
    psp = doc.layouts.get("Layout1")
    vp = psp.add_viewport(
        center=(200, 150), size=(200, 200), view_center_point=(1000, 1000), view_height=3000
    )
    vp.dxf.status = 1
    p = tmp_path / "g21_vp_bom.dxf"
    doc.saveas(str(p))
    _, _, _, m = _run_cli("measure", p, "--layout", "Layout1", "--instances", "--json")
    assert (m or {}).get("total") == 1


@pytest.mark.needs_local_fixture
def test_g22_pdf_preserves_60m_hidden_dashes_and_multileader_parity(tmp_path: Path) -> None:
    import pymupdf  # Hard requirement per v5 §7: never silently skip G22 when pymupdf is missing
    doc = ezdxf.new("R2007", setup=True)
    msp = doc.modelspace()
    msp.add_lwpolyline([(0, 0), (60000, 0), (60000, 40000), (0, 40000)], close=True)
    msp.add_line((5000, 20000), (55000, 20000), dxfattribs={"linetype": "DASHED", "color": 1})
    msp.add_line((5000, 25000), (55000, 25000), dxfattribs={"linetype": "HIDDEN", "color": 3})
    p = tmp_path / "g22_pdf_hidden.dxf"
    doc.saveas(str(p))
    pdf_out = tmp_path / "g22.pdf"
    _run_cli("render", p, "-o", pdf_out, "--json")
    doc_pdf = pymupdf.open(str(pdf_out))
    try:
        dashed = sum(
            1
            for d in doc_pdf[0].get_drawings()
            if d.get("dashes") not in (None, "", "[] 0", "[] 0.0")
        )
    finally:
        doc_pdf.close()
    assert dashed >= 2

    f_ml = (
        REPO_ROOT
        / ".cache_public_dwgs"
        / "autodesk"
        / "architectural_-_annotation_scaling_and_multileaders.dwg"
    )
    assert f_ml.is_file(), f"Missing required local fixture (no silent pass): {f_ml}"
    _, _, _, ins_ml = _run_cli("inspect", f_ml, "--json")
    _, _, _, qt_ml = _run_cli("query", f_ml, "--type", "ANY_TEXT", "--limit", "1", "--json")
    assert ((ins_ml or {}).get("inspect") or {}).get("texts_total") == (qt_ml or {}).get("total")


@pytest.mark.needs_local_fixture
def test_g23_proxy_class_banners_excluded_from_text_and_bbox() -> None:
    f_map = REPO_ROOT / ".cache_public_dwgs" / "gis_samples" / "gdal_Building_A_Floor_0_Mapwize.dwg"
    assert f_map.is_file(), f"Missing required local fixture (no silent skip): {f_map}"
    _, _, _, ins_mp = _run_cli("inspect", f_map, "--full", "--json")
    _, _, _, qa_mp = _run_cli("query", f_map, "--limit", "50000", "--json")
    im = (ins_mp or {}).get("inspect") or {}
    eb = im.get("extents_bbox") or {}
    banners = [t.get("text") for t in (im.get("texts") or []) if "AecArchBase" in (t.get("text") or "")]
    phys = [
        e
        for e in ((qa_mp or {}).get("entities") or [])
        if e.get("etype") not in ("RAY", "XLINE", "ATTDEF", "STITCHED_TOKEN") and e.get("bbox")
    ]
    diag = max(((eb["xmax"] - eb["xmin"]) ** 2 + (eb["ymax"] - eb["ymin"]) ** 2) ** 0.5, 1e-6)
    dev = (
        max(
            abs(eb["xmin"] - min(e["bbox"][0] for e in phys)),
            abs(eb["ymin"] - min(e["bbox"][1] for e in phys)),
            abs(eb["xmax"] - max(e["bbox"][2] for e in phys)),
            abs(eb["ymax"] - max(e["bbox"][3] for e in phys)),
        )
        / diag
    )
    assert banners == []
    assert dev <= 0.01


def test_g24_release_versions_synchronized_and_scripts_help_clean() -> None:
    v_cargo = re.search(
        r'^version\s*=\s*"([^"]+)"', (REPO_ROOT / "rust/cadpeek_rs/Cargo.toml").read_text(), re.M
    ).group(1)
    v_py1 = re.search(
        r'^version\s*=\s*"([^"]+)"', (REPO_ROOT / "pyproject.toml").read_text(), re.M
    ).group(1)
    v_py2 = re.search(
        r'^version\s*=\s*"([^"]+)"', (REPO_ROOT / "rust/cadpeek_rs/pyproject.toml").read_text(), re.M
    ).group(1)
    v_pkg = json.loads((REPO_ROOT / "package.json").read_text())["version"]
    # The newest released section; an `[Unreleased]` section above it is skipped.
    v_chg = re.search(r"## \[(\d[^\]]*)\]", (REPO_ROOT / "CHANGELOG.md").read_text()).group(1)
    assert v_cargo == v_py1 == v_py2 == v_pkg == v_chg

    for script in ("scripts/benchmark_golden.py", "scripts/run_public_dwg_suite.py"):
        cp = subprocess.run([sys.executable, str(REPO_ROOT / script), "--help"], capture_output=True)
        assert cp.returncode == 0, f"{script} --help failed: {cp.stderr.decode(errors='replace')}"


# ===========================================================================
# Part 2: First-Principles Supplement A01-A13
# ===========================================================================


@pytest.mark.parametrize(
    "name,units,side,dimlfac,dimtxt,dimasz,dimdec",
    [
        ("m+DIMLFAC1000", 6, 10.0, 1000.0, 0.25, 0.2, 0),
        ("mm+DIMLFAC0.001", 4, 10000.0, 0.001, 250.0, 200.0, 3),
    ],
)
def test_a01_m2_dimensional_homogeneity_and_total_loops_parity(
    tmp_path: Path,
    name: str,
    units: int,
    side: float,
    dimlfac: float,
    dimtxt: float,
    dimasz: float,
    dimdec: int,
) -> None:
    d = _new_doc(units)
    m = d.modelspace()
    m.add_lwpolyline([(0, 0), (side, 0), (side, side), (0, side)], close=True)
    off = side * 0.1
    for p1, p2, base, ang in [
        ((0, 0), (side, 0), (0, -off), 0),
        ((0, 0), (0, side), (-off, 0), 90),
        ((0, side), (side, side), (0, side + off), 0),
    ]:
        m.add_linear_dim(
            base=base,
            p1=p1,
            p2=p2,
            angle=ang,
            dimstyle="Standard",
            override={"dimlfac": dimlfac, "dimtxt": dimtxt, "dimasz": dimasz, "dimdec": dimdec},
        ).render()
    f = tmp_path / f"a01_{name}.dxf"
    d.saveas(f)
    _, _, _, j = _run_cli("measure", f, "--loops", "--no-vertices", "--json")
    assert j is not None
    tot = j.get("total_net_area_m2")
    lp = [l.get("area_m2") for l in j.get("loops", [])]
    assert tot is None or abs(tot - 100.0) <= 1e-4, f"{name}: wrong total_m2={tot}"
    assert all(v is None or abs(v - 100.0) <= 1e-4 for v in lp), f"{name}: wrong loops_m2={lp}"
    if tot is None:
        assert all(v is None for v in lp), f"{name}: total_m2=None but loops_m2={lp}"
    else:
        assert len(lp) == 1 and lp[0] is not None and abs(lp[0] - tot) <= 1e-3


def test_a02_angular_dim_degrees_no_double_conversion(tmp_path: Path) -> None:
    d = _new_doc()
    d.modelspace().add_angular_dim_2l(
        base=(5, 5), line1=((0, 0), (10, 0)), line2=((0, 0), (0, 10)), dimstyle="Standard"
    ).render()
    f = tmp_path / "a02_ang.dxf"
    d.saveas(f)
    _, _, _, j = _run_cli("inspect", f, "--json")
    angs = [x.get("angle_deg") for x in ((j or {}).get("inspect") or {}).get("dims", [])]
    assert angs and all(a is not None and 0 <= a <= 360 for a in angs), f"angle_deg={angs}"


def test_a03_mtext_column_and_stack_codes_preserve_trailing_text(tmp_path: Path) -> None:
    d = _new_doc()
    m = d.modelspace()
    m.add_mtext(r"COL1\NCOL2 TAIL", dxfattribs={"insert": (0, 0), "char_height": 2.5})
    m.add_mtext(r"ABOVE\XBELOW", dxfattribs={"insert": (0, 20), "char_height": 2.5})
    f = tmp_path / "a03_mtext.dxf"
    d.saveas(f)
    _, _, _, j = _run_cli("query", f, "--type", "ANY_TEXT", "--json")
    txt = " ".join(e.get("text") or "" for e in (j or {}).get("entities", []))
    assert all(k in txt for k in ("COL1", "COL2", "TAIL", "ABOVE", "BELOW")), f"texts={txt!r}"


def test_a04_keyhole_self_touching_polygon_preserves_hole(tmp_path: Path) -> None:
    d = _new_doc()
    d.modelspace().add_lwpolyline(
        [(0, 0), (100, 0), (100, 100), (0, 100), (0, 50), (25, 50), (25, 75), (75, 75), (75, 25), (25, 25), (25, 50), (0, 50)],
        close=True,
    )
    f = tmp_path / "a04_keyhole.dxf"
    d.saveas(f)
    _, _, _, j = _run_cli("measure", f, "--json")
    net = (j or {}).get("total_net_area") or 0.0
    assert abs(net - 7500.0) <= 1e-6 * 7500.0, f"net={net}"


def test_a05_congruence_based_dedup_preserves_cross_rectangles(tmp_path: Path) -> None:
    d = _new_doc()
    m = d.modelspace()
    m.add_lwpolyline([(-5, -10), (5, -10), (5, 10), (-5, 10)], close=True)
    m.add_lwpolyline([(-10, -5), (10, -5), (10, 5), (-10, 5)], close=True)
    f = tmp_path / "a05_cross.dxf"
    d.saveas(f)
    _, _, _, j = _run_cli("measure", f, "--loops", "--no-vertices", "--json")
    assert len((j or {}).get("loops", [])) == 2
    assert abs(((j or {}).get("total_gross_area") or 0.0) - 300.0) <= 1e-6 * 300.0


def test_a06_dimension_extents_include_defpoints_and_block_geometry(tmp_path: Path) -> None:
    d = _new_doc()
    d.modelspace().add_linear_dim(base=(0, 10), p1=(0, 0), p2=(100, 0), dimstyle="Standard").render()
    f = tmp_path / "a06_dimbbox.dxf"
    d.saveas(f)
    _, _, _, j = _run_cli("inspect", f, "--json")
    eb = ((j or {}).get("inspect") or {}).get("extents_bbox") or {}
    assert eb and eb.get("xmax", 0) >= 100.0 - 1e-6 and eb.get("xmin", 1) <= 1e-6 and eb.get("ymin", 1) <= 1e-6


def test_a07_dimlfac_parity_across_inspect_and_query(tmp_path: Path) -> None:
    d = _new_doc()
    d.modelspace().add_linear_dim(
        base=(0, 10), p1=(0, 0), p2=(100, 0), dimstyle="Standard", override={"dimlfac": 2.0}
    ).render()
    f = tmp_path / "a07_dimlfac.dxf"
    d.saveas(f)
    _, _, _, ji = _run_cli("inspect", f, "--json")
    _, _, _, jq = _run_cli("query", f, "--type", "DIMENSION", "--json")
    si = [x.get("shown") for x in ((ji or {}).get("inspect") or {}).get("dims", [])]
    sq = [e.get("text") for e in (jq or {}).get("entities", [])]
    assert si == ["200"] and sq == ["200"], f"inspect={si}, query={sq}"


def test_a08_closed_form_area_perimeter_and_bbox_extrema(tmp_path: Path) -> None:
    d = _new_doc()
    d.modelspace().add_circle((0, 0), 10)
    f = tmp_path / "a08_c.dxf"
    d.saveas(f)
    _, _, _, j = _run_cli("measure", f, "--loops", "--no-vertices", "--json")
    l0 = ((j or {}).get("loops") or [{}])[0]
    assert _rel_err(j.get("total_net_area") or 0.0, math.pi * 100.0) <= 1e-6
    assert _rel_err(l0.get("perimeter") or 0.0, 20.0 * math.pi) <= 1e-6
    lbb = l0.get("bbox") or [0, 0, 0, 0]
    assert max(abs(lbb[0] + 10.0), abs(lbb[1] + 10.0), abs(lbb[2] - 10.0), abs(lbb[3] - 10.0)) <= 1e-6

    d = _new_doc()
    d.modelspace().add_ellipse((0, 0), major_axis=(20, 0), ratio=0.5)
    f = tmp_path / "a08_e.dxf"
    d.saveas(f)
    _, _, _, j = _run_cli("measure", f, "--json")
    assert _rel_err((j or {}).get("total_net_area") or 0.0, math.pi * 200.0) <= 1e-6

    d = _new_doc()
    d.modelspace().add_lwpolyline([(0, 0, 0, 0, 1), (20, 0, 0, 0, 0)], format="xyseb", close=True)
    f = tmp_path / "a08_b.dxf"
    d.saveas(f)
    _, _, _, j = _run_cli("measure", f, "--loops", "--no-vertices", "--json")
    l0 = ((j or {}).get("loops") or [{}])[0]
    assert _rel_err(l0.get("area") or 0.0, math.pi * 50.0) <= 1e-9
    assert _rel_err(l0.get("perimeter") or 0.0, 20.0 + 10.0 * math.pi) <= 1e-6

    d = _new_doc()
    d.modelspace().add_arc((0, 0), 10, 45, 135)
    f = tmp_path / "a08_arc.dxf"
    d.saveas(f)
    _, _, _, j = _run_cli("query", f, "--json")
    bb = ((j or {}).get("entities") or [{}])[0].get("bbox") or [0, 0, 0, 0]
    assert abs(bb[3] - 10.0) <= 1e-9


def test_a09_tilemode_protocol_selects_active_space(tmp_path: Path) -> None:
    d = _new_doc()
    m = d.modelspace()
    for i in range(60):
        m.add_line((i * 100, 0), (i * 100 + 90, 0))
    m.add_line((0, 0), (6000, 1000))
    ps = d.layouts.get("Layout1")
    ps.add_viewport(center=(150, 100), size=(250, 150), view_center_point=(3000, 500), view_height=1500)
    for k in range(15):
        ps.add_line((10 + k, 10), (10 + k, 20))
    for k in range(6):
        ps.add_text(f"NOTE {k}", dxfattribs={"insert": (20, 30 + 5 * k), "height": 2.5})
    d.header["$TILEMODE"] = 1
    f = tmp_path / "a09_tilemode.dxf"
    d.saveas(f)
    _, _, _, j = _run_cli("inspect", f, "--json")
    assert ((j or {}).get("inspect") or {}).get("active_layout") == "Model"


def test_a10_viewport_is_off_flag_hides_instances(tmp_path: Path) -> None:
    d = _new_doc()
    bk = d.blocks.new("DOOR")
    bk.add_lwpolyline([(0, 0), (900, 0), (900, 200), (0, 200)], close=True)
    d.modelspace().add_blockref("DOOR", (500, 500))
    vp = d.layouts.get("Layout1").add_viewport(
        center=(200, 150), size=(200, 200), view_center_point=(1000, 1000), view_height=3000
    )
    vp.dxf.flags = vp.dxf.flags | 0x20000
    f = tmp_path / "a10_vp_off.dxf"
    d.saveas(f)
    _, _, _, j = _run_cli("measure", f, "--layout", "Layout1", "--instances", "--json")
    assert (j or {}).get("total") == 0


def test_a11_constant_attdef_visible_once_per_insert(tmp_path: Path) -> None:
    d = _new_doc()
    bk = d.blocks.new("TAG")
    bk.add_attdef("KIND", (0, 0), dxfattribs={"height": 2.5, "flags": 2}).dxf.text = "CONST_LABEL_X"
    d.modelspace().add_blockref("TAG", (0, 0))
    d.modelspace().add_blockref("TAG", (50, 0))
    f = tmp_path / "a11_const_attdef.dxf"
    d.saveas(f)
    _, _, _, j = _run_cli("query", f, "--type", "ANY_TEXT", "--json")
    hits = sum(1 for e in (j or {}).get("entities", []) if (e.get("text") or "") == "CONST_LABEL_X")
    assert hits == 2


def test_a12_standard_font_percent130_not_rewritten_to_rebar(tmp_path: Path) -> None:
    d = _new_doc()
    d.modelspace().add_text("D%%13012", dxfattribs={"insert": (0, 0), "height": 2.5, "style": "Standard"})
    f = tmp_path / "a12_pct130.dxf"
    d.saveas(f)
    _, _, _, j = _run_cli("query", f, "--type", "ANY_TEXT", "--json")
    texts = [e.get("text") for e in (j or {}).get("entities", [])]
    assert texts and all("Φ(Ⅰ)" not in (x or "") for x in texts), f"texts={texts}"
    assert all(
        not any(0x80 <= ord(ch) <= 0x9F for ch in (x or "")) for x in texts
    ), f"C1 control char leaked in Standard font: {texts}"


def test_a13_scale_invariance_m_vs_mm_area_and_loop_count(tmp_path: Path) -> None:
    sizes = [(0.01, 0.01), (0.0004, 0.0004)]
    got = {}
    for units, k in ((6, 1.0), (4, 1000.0)):
        d = _new_doc(units)
        m = d.modelspace()
        for i, (w, h) in enumerate(sizes):
            x0 = i * 1.0 * k
            m.add_lwpolyline(
                [(x0, 0), (x0 + w * k, 0), (x0 + w * k, h * k), (x0, h * k)], close=True
            )
        f = tmp_path / f"a13_{units}.dxf"
        d.saveas(f)
        _, _, _, j = _run_cli("measure", f, "--loops", "--no-vertices", "--json")
        got[units] = ((j or {}).get("total_net_area") or 0.0, len((j or {}).get("loops", [])))
    a_m, n_m = got[6]
    a_mm, n_mm = got[4]
    assert n_m == n_mm == 2
    assert a_mm > 0 and abs(a_m * 1e6 - a_mm) <= 1e-6 * a_mm, f"m={a_m} mm={a_mm}"


# ===========================================================================
# Part 3: Calibration Chain Probes R1-R7 + Local 5:1 Enlarged Detail Positive R8
# ===========================================================================


@pytest.mark.parametrize(
    "cid,units,side,dims,set_text,truth",
    [
        ("R1", 4, 10000.0, {"text": "2X <>", "dimtxt": 250, "dimasz": 200}, None, 100.0),
        ("R2", 1, 120.0, {"dimtxt": 3, "dimasz": 2}, "10'-0\"", 9.290304),
        ("R3", 1, 126.0, {"dimtxt": 3, "dimasz": 2}, "10'-6\"", 126.0 * 126.0 * 0.0254**2),
        ("R4", 4, 10000.0, {"text": "L=<>", "dimtxt": 250, "dimasz": 200}, None, 100.0),
        ("R5", 4, 12.7, {"dimtxt": 0.5, "dimasz": 0.4}, '1/2"', 12.7 * 12.7 * 1e-6),
        ("R6", 6, 10.0, {"dimlfac": 1000.0, "dimtxt": 0.25, "dimasz": 0.2}, None, 100.0),
        ("R7", 4, 10000.0, {"dimlfac": 0.001, "dimtxt": 250, "dimasz": 200, "dimdec": 3}, None, 100.0),
    ],
)
def test_r1_to_r7_calibration_chain_never_wrong(
    tmp_path: Path,
    cid: str,
    units: int,
    side: float,
    dims: dict,
    set_text: str | None,
    truth: float,
) -> None:
    doc = _make_room_doc(units, side, dims, set_text=set_text)
    f = tmp_path / f"{cid}.dxf"
    doc.saveas(f)
    _, _, _, j = _run_cli("measure", f, "--loops", "--no-vertices", "--json")
    assert j is not None
    tot = j.get("total_net_area_m2")
    lp = [l.get("area_m2") for l in j.get("loops", [])]
    # Precision over recall: NULL is acceptable for ambiguous DIMLFAC (R6/R7), WRONG is never acceptable
    assert tot is None or abs(tot - truth) <= 1e-3 * truth, (
        f"{cid}: truth={truth} got total_m2={tot} src={j.get('scale_source')} cal={j.get('calibrated_scale')}"
    )
    if tot is None:
        assert all(v is None for v in lp), f"{cid}: total_m2=None but loops_m2={lp}"
    else:
        assert len(lp) == 1 and lp[0] is not None and abs(lp[0] - tot) <= 1e-3 * max(tot, 1e-9)


def test_r8_enlarged_5x_detail_dimlfac_02_local_area(tmp_path: Path) -> None:
    # W2 positive case: mm drawing with 5x enlarged detail (DIMLFAC=0.2) -> area = geom * 0.04 * 1e-6
    doc = _make_room_doc(4, 5000.0, {"dimlfac": 0.2, "dimtxt": 150, "dimasz": 120})
    f = tmp_path / "r8_detail_5x.dxf"
    doc.saveas(f)
    _, _, _, j = _run_cli("measure", f, "--loops", "--no-vertices", "--json")
    tot = (j or {}).get("total_net_area_m2")
    expected = (5000.0 * 5000.0) * (0.2**2) * 1e-6  # = 1.0 m2
    assert tot is not None and abs(tot - expected) <= 1e-3 * expected, f"got {tot}, expected {expected}"


# ===========================================================================
# Part 4: Heuristic Perturbation P0-P8
# ===========================================================================


def _inspect_tb(f: Path) -> dict:
    _, _, _, js = _run_cli("inspect", f, "--full", "--json")
    t = ((js or {}).get("inspect") or {}).get("title_block") or {}
    return {
        "no": t.get("drawing_no"),
        "cand": (t.get("drawing_title_candidate") or {}).get("text"),
        "scale": t.get("scale"),
        "date": t.get("date"),
        "fields": t.get("fields") or {},
        "company": t.get("company"),
    }


def _xform_dxf(src: Path, mat: Matrix44, dst: Path) -> Path:
    d = ezdxf.readfile(src)
    for e in list(d.modelspace()):
        e.transform(mat)
    d.saveas(dst)
    return dst


def test_p0_to_p6_titleblock_geometric_invariance(tmp_path: Path) -> None:
    base = tmp_path / "base.dxf"
    _make_tb_dxf(base, "MAIN CANAL ALIGNMENT PLAN", "1:500", "2026-12-10")
    exp = {"no": "EL-PA-101", "cand": "MAIN CANAL ALIGNMENT PLAN", "scale": "1:500"}

    variants = [
        ("P0", base),
        ("P1", _xform_dxf(base, Matrix44.scale(1000, 1000, 1), tmp_path / "s1000.dxf")),
        ("P2", _xform_dxf(base, Matrix44.scale(0.001, 0.001, 1), tmp_path / "s0001.dxf")),
        ("P3", _xform_dxf(base, Matrix44.translate(5e5, 3e6, 0), tmp_path / "tr.dxf")),
        ("P4", _xform_dxf(base, Matrix44.z_rotate(math.pi / 2), tmp_path / "r90.dxf")),
    ]
    d5 = ezdxf.readfile(base)
    for k in range(60):
        d5.modelspace().add_text(
            f"CH {k}+000 OBLIQUE RIVER CHANNEL EXCAVATION SLOPE 1:1.5",
            dxfattribs={"insert": (60 + k * 8, 120 + k * 6), "height": 3.5, "rotation": 35.0},
        )
    f5 = tmp_path / "p5.dxf"
    d5.saveas(f5)
    variants.append(("P5", f5))

    d6 = ezdxf.readfile(base)
    for k in range(12):
        d6.modelspace().add_text(
            f"CH {k}+000 RIVER",
            dxfattribs={"insert": (100 + k * 25, 150 + k * 17), "height": 3.5, "rotation": 62.0},
        )
    f6 = tmp_path / "p6.dxf"
    d6.saveas(f6)
    variants.append(("P6", f6))

    for tag, f in variants:
        tb = _inspect_tb(f)
        for k, v in exp.items():
            assert tb.get(k) == v, f"{tag} broke {k}: got {tb.get(k)!r}, expected {v!r}"


@pytest.mark.parametrize("lab", ["建设单位", "施工单位", "监理单位", "审定人"])
def test_p7_unlisted_compound_labels_captured_by_topology(tmp_path: Path, lab: str) -> None:
    base = tmp_path / "base.dxf"
    _make_tb_dxf(base, "MAIN CANAL ALIGNMENT PLAN", "1:500", "2026-12-10")
    d = ezdxf.readfile(base)
    for e in d.modelspace().query("TEXT"):
        if e.dxf.text == "设计单位":
            e.dxf.text = lab
        elif e.dxf.text == "华东水利勘测设计研究院":
            e.dxf.text = "某某工程有限公司"
    f = tmp_path / f"p7_{lab}.dxf"
    d.saveas(f)
    tb = _inspect_tb(f)
    fields = tb["fields"]
    assert fields.get(lab) == "某某工程有限公司", f"label {lab!r} missing/wrong in fields={fields}"
    assert not any(k != lab and lab.startswith(k) for k in fields), f"prefix split in fields={fields}"


@pytest.mark.parametrize(
    "raw_scale,expected",
    [
        ("1:100", "1:100"),
        ("1 : 50", "1 : 50"),
        ("NTS", "NTS"),
        ("AS SHOWN", "AS SHOWN"),
        ("DINA", None),
        ("ADINA", None),
        ('1/4" = 1\'-0"', '1/4" = 1\'-0"'),
        ("1:1.5", "1:1.5"),
        ("比例 1:200", "比例 1:200"),
    ],
)
def test_p8_scale_grammar_perturbation(tmp_path: Path, raw_scale: str, expected: str | None) -> None:
    f = tmp_path / "p8.dxf"
    _make_tb_dxf(f, "PLAN", raw_scale, "2026-12-10")
    tb = _inspect_tb(f)
    if raw_scale == "比例 1:200":
        assert tb["scale"] in ("1:200", "比例 1:200"), f"got scale={tb['scale']!r}"
    else:
        assert tb["scale"] == expected, f"raw={raw_scale!r} -> got {tb['scale']!r}, expected {expected!r}"


# ===========================================================================
# Part 5: W3 Translation Invariance & W4 Partial-Overlap Net Area (p20)
# ===========================================================================


def test_w3_synthetic_translation_1e7_invariance(tmp_path: Path) -> None:
    d0 = _new_doc(6)
    m0 = d0.modelspace()
    m0.add_lwpolyline([(0, 0), (10, 0), (10, 8), (0, 8)], close=True)
    m0.add_lwpolyline([(2, 2), (4, 2), (4, 4), (2, 4)], close=True)
    m0.add_circle((20, 5), 3.0)
    f0 = tmp_path / "orig.dxf"
    d0.saveas(f0)

    f1 = _xform_dxf(f0, Matrix44.translate(1e7, -1e7, 0), tmp_path / "shifted_1e7.dxf")
    _, _, _, m_orig = _run_cli("measure", f0, "--loops", "--no-vertices", "--json")
    _, _, _, m_shft = _run_cli("measure", f1, "--loops", "--no-vertices", "--json")
    assert len(m_orig["loops"]) == len(m_shft["loops"]) == 3
    assert _rel_err(m_orig["total_net_area"], m_shft["total_net_area"]) <= 1e-6
    assert _rel_err(m_orig["total_gross_area"], m_shft["total_gross_area"]) <= 1e-6


def test_w4_p20_partially_overlapping_squares_not_subtracted(tmp_path: Path) -> None:
    d = _new_doc(4)
    m = d.modelspace()
    m.add_lwpolyline([(0, 0), (10, 0), (10, 10), (0, 10)], close=True)
    m.add_lwpolyline([(5, 5), (15, 5), (15, 15), (5, 15)], close=True)
    f = tmp_path / "p20_overlap.dxf"
    d.saveas(f)
    _, _, _, j = _run_cli("measure", f, "--loops", "--no-vertices", "--json")
    assert abs((j or {}).get("total_gross_area", 0.0) - 175.0) <= 1e-6 * 175.0
    assert abs((j or {}).get("total_net_area", 0.0) - 175.0) <= 1e-6 * 175.0
