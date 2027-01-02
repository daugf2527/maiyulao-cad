"""v6 Master First-Principles Architecture & Surgical Regression Gate.

Verifies all 20 mathematical, physical, CAD-protocol, data-structure, security,
and schema-parity invariants on the compiled release `maiyulao-cad` binary.
Every expected value is an exact analytic / protocol ground truth.
"""
from __future__ import annotations

import json
import math
import os
import struct
import subprocess
from pathlib import Path

import ezdxf
import pytest

REPO = Path(__file__).resolve().parents[1]
BIN = Path(
    os.environ.get("MAIYULAO_CAD_BIN")
    or os.environ.get("CAD_BIN")
    or os.environ.get("CADPEEK_CLI_BIN")
    or str(REPO / "rust" / "cadpeek_rs" / "target" / "release" / "maiyulao-cad")
)
PUB = REPO / "tests" / "fixtures" / "public_dwgs"


def _run_cli(*args, env_extra: dict[str, str] | None = None, timeout: int = 90):
    assert BIN.is_file(), f"Release binary missing: {BIN}"
    env = dict(os.environ)
    if env_extra:
        env.update(env_extra)
    p = subprocess.run(
        [str(BIN), *map(str, args)],
        capture_output=True,
        text=True,
        timeout=timeout,
        env=env,
    )
    js = None
    try:
        js = json.loads(p.stdout)
    except Exception:
        pass
    return p.returncode, p.stdout, p.stderr, js


def _rel(a: float, b: float) -> float:
    return abs(a - b) / max(abs(b), 1e-300)


def test_v6_static_zero_tls_decode_guard():
    src_roots = (REPO / "rust/cadpeek_rs/src", REPO / "rust/plugins/domains", REPO / "rust/crates/cad-json-projection/src")
    forbidden = ("ACTIVE_DECODE_SCOPE", "CURRENT_DOC_TEXT_CTX", "DocTextDecodeGuard")
    hits = []
    for rs in (p for root in src_roots for p in root.rglob("*.rs")):
        txt = rs.read_text(encoding="utf-8", errors="ignore")
        for sym in forbidden:
            if sym in txt:
                hits.append(f"{rs.relative_to(REPO)}:{sym}")
    assert not hits, f"Forbidden TLS decode symbols still present: {hits}"


def test_v6_01_mtext_tabs_colors_stack_overline_and_shift_jis(tmp_path: Path):
    d = ezdxf.new("R2018")
    m = d.modelspace()
    m.add_mtext(r"{\pxi-2,l4,t4;1.\tPump A\P2.\tPump B}", dxfattribs={"insert": (0, 0), "char_height": 3.0})
    m.add_mtext(r"\C1;2400", dxfattribs={"insert": (0, 20), "char_height": 3.0})
    m.add_mtext(r"\C2;120.5", dxfattribs={"insert": (0, 40), "char_height": 3.0})
    m.add_mtext(r"50{\S+0.05;}", dxfattribs={"insert": (0, 60), "char_height": 3.0})
    m.add_mtext(r"\OOVER\o \KSTRIKE\k", dxfattribs={"insert": (0, 100), "char_height": 3.0})
    m.add_text(r"SJIS=\M+182A0", dxfattribs={"insert": (0, 80), "height": 3.0})
    fp = tmp_path / "v6_01_mtext.dxf"
    d.saveas(fp)
    rc, _, _, jq = _run_cli("query", fp, "--type", "ANY_TEXT", "--json")
    assert rc == 0
    txts = [e.get("text") or "" for e in (jq or {}).get("entities") or []]
    joined = " | ".join(txts)
    assert "Pump A" in joined and "Pump B" in joined
    assert any(t.strip() == "2400" for t in txts)
    assert any(t.strip() == "120.5" for t in txts)
    assert any(t.strip() == "50+0.05" for t in txts)
    assert any(t.strip() == "OVER STRIKE" for t in txts)
    assert "あ" in joined


def test_mtext_hanging_indent_is_shared_by_svg_and_query(tmp_path: Path):
    from xml.etree import ElementTree

    doc = ezdxf.new("R2010")
    model = doc.modelspace()
    model.add_mtext(
        r"\pxi-3,l3,t3;1.\tAAAA BBBB CCCC DDDD EEEE FFFF\P2.\tGGGG",
        dxfattribs={"char_height": 2.5, "width": 40},
    )
    model.add_mtext(r"\pxl3;Indented", dxfattribs={"char_height": 2.5, "insert": (0, 10)})
    path = tmp_path / "numbered.dxf"
    doc.saveas(path)
    rc, _, _, result = _run_cli("query", path, "--type", "MTEXT", "--json")
    assert rc == 0
    boxes = {e["text"]: e["bbox"] for e in result["entities"]}
    assert boxes["Indented"][0] == pytest.approx(7.5)
    numbered = boxes["1. AAAA BBBB CCCC DDDD EEEE FFFF\n2. GGGG"]
    assert numbered[0] == pytest.approx(0)
    assert numbered[2] <= 40

    svg = tmp_path / "numbered.svg"
    rc, _, _, _ = _run_cli("render", path, "-o", svg, "--max-px", "2000", "--json")
    assert rc == 0
    runs = {node.text: node for node in ElementTree.parse(svg).findall(".//{*}text")}
    label = runs.pop("1.")
    assert float(runs.pop("2.").attrib["x"]) == pytest.approx(float(label.attrib["x"]))
    body = next(node for text, node in runs.items() if text.startswith("AAAA"))
    last = next(node for text, node in runs.items() if text.endswith("FFFF"))
    assert float(last.attrib["y"]) > float(body.attrib["y"])
    # An SVG em spans 1.28 text heights. All body lines start three heights in.
    x = float(label.attrib["x"]) + 3 * float(label.attrib["font-size"]) / 1.28
    for node in runs.values():
        assert float(node.attrib["x"]) == pytest.approx(x, abs=0.02)


def test_mtext_aligned_lines_sit_between_indent_and_right_margin(tmp_path: Path):
    def bbox(content: str, width: float) -> list[float]:
        doc = ezdxf.new("R2010")
        attribs = {"char_height": 2.5, "attachment_point": 1}
        if width:
            attribs["width"] = width
        doc.modelspace().add_mtext(content, dxfattribs=attribs)
        path = tmp_path / f"aligned_{len(list(tmp_path.iterdir()))}.dxf"
        doc.saveas(path)
        rc, _, _, result = _run_cli("query", path, "--type", "MTEXT", "--json")
        assert rc == 0
        (entity,) = result["entities"]
        return entity["bbox"]

    w = bbox("AAAA", 0)[2]
    width = 3 + 2 + 1.5 * w + 4
    # Centered: the first line between left+indent and W-right, the continuation from left.
    centered = bbox(r"\pqc,i2,l3,r4;AAAA AAAA", width)
    assert centered[1] < -2.5  # wrapped onto a second line
    first = 0.5 * (3 + 2 + width - 4) - 0.5 * w
    continuation = 0.5 * (3 + width - 4) - 0.5 * w
    assert centered[0] == pytest.approx(continuation)
    assert centered[2] == pytest.approx(first + w)
    # Right-aligned: both lines end at W-right.
    right = bbox(r"\pqr,i2,l3,r4;AAAA AAAA", width)
    assert right[0] == pytest.approx(width - 4 - w)
    assert right[2] == pytest.approx(width - 4)
    # Omitted stops carry over; a trailing tab adds no ink.
    assert bbox(r"\pt16;A\tB\PC\tD", 0)[2] == pytest.approx(16 + bbox("D", 0)[2])
    assert bbox(r"\ptr20;A\t", 0) == pytest.approx(bbox("A", 0))


def test_v6_02_acad_table_large_integer_cell_not_killed(tmp_path: Path):
    fp = tmp_path / "v6_02_table.dxf"
    fp.write_text(
        "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1024\n0\nENDSEC\n"
        "0\nSECTION\n2\nENTITIES\n"
        "0\nACAD_TABLE\n5\n90\n8\n0\n100\nAcDbEntity\n100\nAcDbBlockReference\n10\n0\n20\n0\n30\n0\n"
        "100\nAcDbTable\n90\n2\n91\n1\n92\n1\n"
        "301\nCELL_VALUE\n90\n1\n91\n2500000\n304\nACVALUE_END\n"
        "0\nENDSEC\n0\nEOF\n",
        encoding="ascii",
    )
    rc, _, err, js = _run_cli("inspect", fp, "--json")
    assert rc == 0, f"err={err}"
    assert (js or {}).get("ok") or ((js or {}).get("inspect") or {}).get("ok")


def test_v6_03_multiscale_modelspace_scale_zones_and_header_fallback(tmp_path: Path):
    d = ezdxf.new("R2018", setup=True)
    d.header["$INSUNITS"] = 4
    m = d.modelspace()
    m.add_lwpolyline([(0, 0), (10000, 0), (10000, 10000), (0, 10000)], close=True)  # 100 m2
    for i in range(9):
        m.add_linear_dim(
            base=(0, -300 * (i + 1)),
            p1=(0, 0),
            p2=(10000, 0),
            dimstyle="Standard",
            override={"dimlfac": 1.0, "dimtxt": 200},
        ).render()
    m.add_lwpolyline([(30000, 0), (50000, 0), (50000, 20000), (30000, 20000)], close=True)  # 10x detail -> 4 m2
    for i in range(2):
        m.add_linear_dim(
            base=(30000, -500 * (i + 1)),
            p1=(30000, 0),
            p2=(50000, 0),
            dimstyle="Standard",
            override={"dimlfac": 0.1, "dimtxt": 200},
        ).render()
    fp = tmp_path / "v6_03_multiscale.dxf"
    d.saveas(fp)
    rc, _, _, jm = _run_cli("measure", fp, "--json")
    assert rc == 0
    m2 = jm.get("total_net_area_m2")
    assert m2 is None or _rel(m2, 104.0) <= 1e-2
    assert jm.get("area_m2_unavailable_reason") == "multi_scale_modelspace"
    zones = jm.get("scale_zones") or []
    assert len(zones) == 2
    zone_sum = sum(z["net_area_m2"] for z in zones)
    assert _rel(zone_sum, 104.0) <= 1e-4

    # Dual-tier header fallback on unannotated drawing with explicit $INSUNITS=4
    d_un = ezdxf.new("R2018", setup=True)
    d_un.header["$INSUNITS"] = 4
    d_un.modelspace().add_lwpolyline([(0, 0), (5000, 0), (5000, 4000), (0, 4000)], close=True)
    fp_un = tmp_path / "v6_03_unannotated.dxf"
    d_un.saveas(fp_un)
    _, _, _, j_un = _run_cli("measure", fp_un, "--json")
    assert j_un.get("total_net_area_m2") is None
    assert _rel(j_un.get("header_insunits_area_m2") or 0.0, 20.0) <= 1e-6
    assert j_un.get("area_m2_confidence") == "header_declared_unverified"


def test_v6_04_clause_split_unit_note_voting(tmp_path: Path):
    def unit_case(tag: str, notes: list[tuple[str, tuple[float, float]]]):
        dd = ezdxf.new("R2018", setup=True)
        dd.header["$INSUNITS"] = 0
        mm = dd.modelspace()
        mm.add_lwpolyline([(0, 0), (10, 0), (10, 10), (0, 10)], close=True)
        for p1, p2, base, ang in [
            ((0, 0), (10, 0), (0, -1), 0),
            ((0, 0), (0, 10), (-1, 0), 90),
            ((0, 10), (10, 10), (0, 11), 0),
        ]:
            mm.add_linear_dim(base=base, p1=p1, p2=p2, angle=ang, dimstyle="Standard", override={"dimtxt": 0.3}).render()
        for txt, pos in notes:
            mm.add_mtext(txt, dxfattribs={"insert": pos, "char_height": 0.4})
        fp = tmp_path / f"v6_04_{tag}.dxf"
        dd.saveas(fp)
        _, _, _, jj = _run_cli("measure", fp, "--json")
        return (jj or {}).get("total_net_area_m2")

    u_a = unit_case("a", [("说明：本图尺寸均以米为单位。", (0, 14))])
    u_b = unit_case("b", [("1. 标高以米计。\\P2. 平面尺寸均以米计。", (0, 14))])
    u_c = unit_case("c", [("大样A尺寸以mm计", (20, 2)), ("总说明：1. 本图尺寸均以米计。", (0, 14))])
    u_conflict = unit_case("d", [("总说明：本图尺寸均以mm计。", (0, 14)), ("设计说明：全图尺寸均以米计。", (0, 18))])
    assert u_a is not None and _rel(u_a, 100.0) <= 1e-3
    assert u_b is not None and _rel(u_b, 100.0) <= 1e-3
    assert u_c is None or _rel(u_c, 100.0) <= 1e-3
    assert u_conflict is None


def test_v6_05_spaced_chinese_scale_accepted(tmp_path: Path):
    d = ezdxf.new("R2007")
    m = d.modelspace()
    for x0, y0, x1, y1 in [
        (0, 0, 841, 0), (841, 0, 841, 594), (841, 594, 0, 594), (0, 594, 0, 0),
        (600, 0, 841, 0), (600, 25, 841, 25), (600, 50, 841, 50),
        (600, 0, 600, 50), (670, 0, 670, 25), (841, 0, 841, 50),
    ]:
        m.add_line((x0, y0), (x1, y1))
    m.add_text("施工总平面布置图", dxfattribs={"insert": (610, 32), "height": 6.0})
    m.add_text("比 例", dxfattribs={"insert": (605, 8), "height": 3.5})
    m.add_text("见  图", dxfattribs={"insert": (680, 8), "height": 3.5})
    fp = tmp_path / "v6_05.dxf"
    d.saveas(fp)
    _, _, _, ji = _run_cli("inspect", fp, "--json")
    sc = (((ji or {}).get("inspect") or {}).get("title_block") or {}).get("scale")
    assert sc is not None and "见" in sc and "图" in sc


def test_v6_06_tilemode0_inspect_query_text_parity():
    for fn in ("plot_screening_and_fill_patterns.dwg", "blocks_and_tables_-_metric.dwg"):
        fp = PUB / fn
        if not fp.is_file():
            pytest.skip(f"missing public fixture {fp}")
        _, _, _, ji = _run_cli("inspect", fp, "--full", "--json")
        ins = (ji or {}).get("inspect") or {}
        ly = ins.get("raw_layout") or ins.get("active_layout")
        _, _, _, jq = _run_cli("query", fp, "--layout", ly, "--type", "ANY_TEXT", "--limit", "1", "--json")
        assert ins.get("texts_total") == (jq or {}).get("total"), fn


def test_v6_07_tilemode0_measure_norm_and_audit_health_layout(tmp_path: Path):
    d = ezdxf.new("R2018", setup=True)
    d.header["$INSUNITS"] = 6
    d.header["$TILEMODE"] = 0
    d.modelspace().add_lwpolyline([(5000, 5000), (5010, 5000), (5010, 5010), (5000, 5010)], close=True)
    ps = d.layouts.get("Layout1")
    ps.add_lwpolyline([(0, 0), (841, 0), (841, 594), (0, 594)], close=True)
    ps.add_viewport(center=(400, 300), size=(200, 200), view_center_point=(5005, 5005), view_height=20)
    fp = tmp_path / "v6_07.dxf"
    d.saveas(fp)
    _, _, _, jm = _run_cli("measure", fp, "--norm", "0,0,0.99,0.99", "--json")
    _, _, _, ja = _run_cli("audit", fp, "--json")
    assert _rel((jm or {}).get("total_gross_area") or 0.0, 100.0) <= 1e-4
    assert (ja or {}).get("active_layout") == "Model"
    assert ((ja or {}).get("health") or {}).get("layout") == "Model"


def test_v6_08_sheared_circle_exact_ellipse_bbox(tmp_path: Path):
    d = ezdxf.new("R2018")
    bc = d.blocks.new("BC")
    bc.add_circle((0, 0), 10.0)
    bm = d.blocks.new("BM")
    bm.add_blockref("BC", (0, 0), dxfattribs={"rotation": 45.0})
    d.modelspace().add_blockref("BM", (0, 0), dxfattribs={"xscale": 2.0, "yscale": 1.0})
    fp = tmp_path / "v6_08.dxf"
    d.saveas(fp)
    _, _, _, jr = _run_cli("render", fp, "-o", tmp_path / "v6_08.svg", "--json")
    _, _, _, jq = _run_cli("query", fp, "--json")
    rbb = (jr or {}).get("bbox") or [0, 0, 0, 0]
    qbb = (((jq or {}).get("entities") or [{}])[0]).get("bbox") or [0, 0, 0, 0]
    assert max(
        abs(rbb[0] + 20), abs(rbb[1] + 10), abs(rbb[2] - 20), abs(rbb[3] - 10),
        abs(qbb[0] + 20), abs(qbb[1] + 10), abs(qbb[2] - 20), abs(qbb[3] - 10),
    ) <= 0.05


def test_v6_09_affine_jacobian_and_curved_slot(tmp_path: Path):
    d = ezdxf.new("R2018")
    d.header["$INSUNITS"] = 4
    bs = d.blocks.new("SEMI")
    bs.add_lwpolyline([(0, 0, 0, 0, 1.0), (20, 0, 0, 0, 0.0)], format="xyseb", close=True)
    d.modelspace().add_blockref("SEMI", (0, 0), dxfattribs={"xscale": 3.0, "yscale": 1.0})
    f1 = tmp_path / "v6_09a.dxf"
    d.saveas(f1)
    _, _, _, jm1 = _run_cli("measure", f1, "--json")
    assert _rel(jm1["total_gross_area"], 150.0 * math.pi) <= 1e-5

    d2 = ezdxf.new("R2018")
    d2.header["$INSUNITS"] = 4
    m2 = d2.modelspace()
    m2.add_line((0, -10), (20, -10))
    m2.add_line((20, 10), (0, 10))
    m2.add_arc((20, 0), 10, -90, 90)
    m2.add_arc((0, 0), 10, 90, 270)
    f2 = tmp_path / "v6_09b.dxf"
    d2.saveas(f2)
    _, _, _, jm2 = _run_cli("measure", f2, "--loops", "--no-vertices", "--json")
    lp = jm2["loops"][0]
    assert _rel(lp["area"], 400.0 + 100.0 * math.pi) <= 1e-5
    assert _rel(lp["perimeter"], 40.0 + 20.0 * math.pi) <= 1e-5


def test_v6_10_fit_point_only_natural_cubic_c2_spline(tmp_path: Path):
    # Exact AutoCAD/BricsCAD chord-length Natural C^2 cubic spline (M_0 = M_{n-1} = 0)
    # through (0,0)-(50,40)-(100,0): y(u) = 40*(1.5*u - 0.5*u^3), exact analytic arc length = 131.536028
    # (vs straight chord polyline = 128.062485, quadratic parabola = 133.370540).
    d = ezdxf.new("R2018")
    d.header["$INSUNITS"] = 4
    d.modelspace().add_spline(fit_points=[(0, 0, 0), (50, 40, 0), (100, 0, 0)])
    fp = tmp_path / "v6_10.dxf"
    d.saveas(fp)
    _, _, _, jm = _run_cli("measure", fp, "--json")
    got = jm["total_linear_length"]
    assert abs(got - 131.536028) <= 0.05, f"got={got}"


def test_v6_11_pinch_vertex_open_line_hole_subtracted(tmp_path: Path):
    d = ezdxf.new("R2018")
    d.header["$INSUNITS"] = 4
    m = d.modelspace()
    for p1, p2 in [((0, 0), (50, 0)), ((50, 0), (100, 0)), ((100, 0), (100, 100)), ((100, 100), (0, 100)), ((0, 100), (0, 0))]:
        m.add_line(p1, p2)
    for p1, p2 in [((50, 0), (70, 20)), ((70, 20), (50, 40)), ((50, 40), (30, 20)), ((30, 20), (50, 0))]:
        m.add_line(p1, p2)
    fp = tmp_path / "v6_11.dxf"
    d.saveas(fp)
    _, _, _, jm = _run_cli("measure", fp, "--json")
    assert _rel(jm["total_gross_area"], 10000.0) <= 1e-6
    assert _rel(jm["total_net_area"], 9200.0) <= 1e-6


def test_v6_12_gap_tol_closes_wall_corner(tmp_path: Path):
    d = ezdxf.new("R2018")
    d.header["$INSUNITS"] = 4
    m = d.modelspace()
    m.add_line((0, 0), (6000, 0))
    m.add_line((6000, 0.5), (6000, 4000))
    m.add_line((6000, 4000), (0, 4000))
    m.add_line((0, 4000), (0, 0))
    fp = tmp_path / "v6_12.dxf"
    d.saveas(fp)
    rc, _, _, jm = _run_cli("measure", fp, "--gap-tol", "1.0", "--json")
    assert rc == 0
    assert _rel(jm["total_gross_area"], 24_000_000.0) <= 1e-3


def test_v6_13_diff_translation_invariant_no_grid_cliff(tmp_path: Path):
    dc1 = ezdxf.new("R2018")
    dc1.modelspace().add_lwpolyline([(0.0049, 0), (100.0049, 0), (100.0049, 60), (0.0049, 60)], close=True)
    dc2 = ezdxf.new("R2018")
    dc2.modelspace().add_lwpolyline([(0.0051, 0), (100.0051, 0), (100.0051, 60), (0.0051, 60)], close=True)
    f1, f2 = tmp_path / "v6_13a.dxf", tmp_path / "v6_13b.dxf"
    dc1.saveas(f1)
    dc2.saveas(f2)
    _, _, _, jdf = _run_cli("diff", f1, f2, "--tol", "0.01", "--json")
    assert len(jdf.get("changes") or []) == 0


def test_v6_14_per_doc_xref_codepage_isolation(tmp_path: Path):
    f_ch = tmp_path / "v6_14_child.dxf"
    f_ch.write_text(
        "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1024\n9\n$DWGCODEPAGE\n3\nANSI_1252\n0\nENDSEC\n"
        "0\nSECTION\n2\nENTITIES\n0\nTEXT\n8\n0\n7\nStandard\n10\n0\n20\n0\n30\n0\n40\n5\n1\nCHILD=%%131\n0\nENDSEC\n0\nEOF\n",
        encoding="ascii",
    )
    dh = ezdxf.new("R2010")
    dh.add_xref_def(filename="v6_14_child.dxf", name="XCH")
    dh.modelspace().add_blockref("XCH", (0, 0))
    dh.modelspace().add_text("HOST=%%132", dxfattribs={"insert": (0, 30), "height": 5})
    f_ho = tmp_path / "v6_14_host.dxf"
    dh.saveas(f_ho)
    f_ho.write_bytes(f_ho.read_bytes().replace(b"ANSI_1252", b"ANSI_936"))
    _, _, _, jq = _run_cli("query", f_ho, "--type", "ANY_TEXT", "--json")
    got = sorted(e.get("text") or "" for e in jq.get("entities") or [])
    assert got == ["CHILD=ƒ", "HOST=%%132"]


def test_v6_15_default_xref_sandbox_blocks_traversal(tmp_path: Path):
    sub_d = tmp_path / "sandbox_sub"
    sub_d.mkdir()
    sec = tmp_path / "outside_secret.dxf"
    ds = ezdxf.new("R2018")
    ds.modelspace().add_text("LEAKED_OUTSIDE_SECRET", dxfattribs={"height": 5})
    ds.saveas(sec)
    dhs = ezdxf.new("R2018")
    dhs.add_xref_def(filename="../outside_secret.dxf", name="XOUT")
    dhs.modelspace().add_blockref("XOUT", (0, 0))
    f15 = sub_d / "host.dxf"
    dhs.saveas(f15)
    _, _, _, jq = _run_cli("query", f15, "--type", "ANY_TEXT", "--json")
    leaked = [e.get("text") for e in jq.get("entities") or [] if "LEAKED_OUTSIDE_SECRET" in (e.get("text") or "")]
    assert not leaked


def _dwg_project_with_xref(tmp_path: Path, xref: str) -> Path:
    """`proj/sub/host.dxf` attaching `xref`, with a DWG in both `proj` and `proj/sub`."""
    proj = tmp_path / "proj"
    sub = proj / "sub"
    sub.mkdir(parents=True)
    (proj / "decoy.dwg").write_bytes(b"AC1032")
    (sub / "sibling.dwg").write_bytes(b"AC1032")
    for name, text in (("outside_secret.dxf", "LEAKED_OUTSIDE_SECRET"), ("TK.dxf", "PROJECT_TITLE_BLOCK")):
        doc = ezdxf.new("R2018")
        doc.modelspace().add_text(text, dxfattribs={"height": 5})
        doc.saveas(proj / name)
    host = ezdxf.new("R2018")
    host.add_xref_def(filename=xref, name="XREF0")
    host.modelspace().add_blockref("XREF0", (0, 0))
    f = sub / "host.dxf"
    host.saveas(f)
    return f


def _texts(path: Path, sandbox: str | None) -> list[str]:
    env = {"CADPEEK_XREF_ROOT": "", "MAIYULAO_XREF_ROOT": ""}
    if sandbox is not None:
        env.update({"CADPEEK_XREF_SANDBOX": sandbox, "MAIYULAO_XREF_SANDBOX": sandbox})
    _, _, _, jq = _run_cli("query", path, "--type", "ANY_TEXT", "--json", env_extra=env)
    return [e.get("text") or "" for e in (jq or {}).get("entities") or []]


@pytest.mark.parametrize("sandbox", [None, "strict", "same_dir", "same_dir_or_subdir"])
def test_v6_15_dwg_project_does_not_widen_default_or_strict_sandbox(tmp_path: Path, sandbox):
    # DWGs in the host's directory and its parent must not lift the sandbox root onto the parent.
    host = _dwg_project_with_xref(tmp_path, "../outside_secret.dxf")
    assert not [t for t in _texts(host, sandbox) if "LEAKED_OUTSIDE_SECRET" in t]


def test_v6_15_project_root_sandbox_is_opt_in(tmp_path: Path):
    host = _dwg_project_with_xref(tmp_path, "..\\TK.dxf")
    assert not [t for t in _texts(host, None) if "PROJECT_TITLE_BLOCK" in t]
    assert [t for t in _texts(host, "project_root") if "PROJECT_TITLE_BLOCK" in t]


def test_v6_16_wipeout_occlusion_and_opt_in_flag(tmp_path: Path):
    d = ezdxf.new("R2018", setup=True)
    d.header["$INSUNITS"] = 4
    m = d.modelspace()
    m.add_text("WIPED_OUT_OLD_TEXT", dxfattribs={"insert": (10, 10), "height": 5.0})
    m.add_lwpolyline([(0, 0), (100, 0), (100, 40), (0, 40)], close=True)
    m.add_wipeout([(-5, -5), (120, -5), (120, 50), (-5, 50)])
    m.add_text("ACTIVE_VISIBLE_TEXT", dxfattribs={"insert": (10, 80), "height": 5.0})
    fp = tmp_path / "v6_16.dxf"
    d.saveas(fp)
    _, _, _, jq = _run_cli("query", fp, "--type", "ANY_TEXT", "--json")
    active = [e.get("text") for e in jq.get("entities") or [] if not e.get("occluded_by_wipeout")]
    assert "WIPED_OUT_OLD_TEXT" not in active and "ACTIVE_VISIBLE_TEXT" in active

    _, _, _, jq_inc = _run_cli("query", fp, "--type", "ANY_TEXT", "--include-occluded", "--json")
    all_txts = {e.get("text"): e.get("occluded_by_wipeout") for e in jq_inc.get("entities") or []}
    assert all_txts.get("WIPED_OUT_OLD_TEXT") is True


def test_v6_17_r2018_multiline_attrib_embedded_mtext(tmp_path: Path):
    d = ezdxf.new("R2018")
    bk = d.blocks.new("TB_ML")
    bk.add_attdef("TITLE", (0, 0), dxfattribs={"height": 5.0, "prompt": "Drawing Title:"})
    br = d.modelspace().add_blockref("TB_ML", (0, 0))
    att = br.add_attrib("TITLE", "LINE1_ONLY", (0, 0), dxfattribs={"height": 5.0})
    mp = ezdxf.new("R2018").modelspace().add_mtext(r"{\fSimHei;LINE1_FULL}\PLINE2_SUBTITLE")
    att.embed_mtext(mp)
    att.dxf.text = "LINE1_ONLY"
    fp = tmp_path / "v6_17.dxf"
    d.saveas(fp)
    _, _, _, jq = _run_cli("query", fp, "--type", "ANY_TEXT", "--json")
    joined = " ".join(e.get("text") or "" for e in jq.get("entities") or [])
    assert "LINE1_FULL" in joined and "LINE2_SUBTITLE" in joined
    assert "\\P" not in joined and "\\f" not in joined


def test_single_line_attrib_attdef_keep_literal_backslashes_like_text(tmp_path: Path):
    # Single-line ATTRIB/ATTDEF decode like TEXT (only %%x, \U+, \M+): `\P` in a Windows
    # path is not a paragraph break and `{\`/`\A1` are not MTEXT codes (#1219).
    val = r"D:\Projects\P001\new\Asm{\x}\A1.dwg"
    d = ezdxf.new("R2018")
    bk = d.blocks.new("TB_PATH")
    bk.add_attdef("PATH", (0, 0), dxfattribs={"height": 2.5})
    bk.add_attdef("CPATH", (0, -10), text=val, dxfattribs={"height": 2.5, "flags": 2})
    msp = d.modelspace()
    att = msp.add_blockref("TB_PATH", (0, 0)).add_attrib("PATH", val, (0, 0), dxfattribs={"height": 2.5})
    assert not att.has_embedded_mtext_entity
    msp.add_text(val, dxfattribs={"height": 2.5, "insert": (0, -20)})
    fp = tmp_path / "attrib_literal_backslash.dxf"
    d.saveas(fp)

    _, _, err, jq = _run_cli("query", fp, "--type", "ATTRIB,ATTDEF,TEXT", "--json")
    texts = {}
    for e in (jq or {}).get("entities") or []:
        texts.setdefault(e["etype"], []).append(e.get("text"))
    assert texts.get("TEXT") == [val], (texts, err)
    # The variable ATTRIB and the constant ATTDEF the INSERT shows (extract_attdef_text).
    assert texts.get("ATTRIB") == [val, val], texts

    _, _, _, jt = _run_cli("query", fp, "--text", "Projects", "--json")
    hits = {e["etype"] for e in (jt or {}).get("entities") or []}
    assert {"ATTRIB", "TEXT"} <= hits, hits

    _, _, _, ji = _run_cli("inspect", fp, "--json")
    inspect_texts = [
        t.get("text") for t in ((ji or {}).get("inspect") or {}).get("texts") or [] if t.get("type") == "ATTRIB"
    ]
    assert inspect_texts and all(t == val for t in inspect_texts), inspect_texts


def test_v6_18_top_right_din_jis_three_line_table_and_2line_note(tmp_path: Path):
    # Top-right TB
    da = ezdxf.new("R2007")
    ma = da.modelspace()
    ma.add_lwpolyline([(0, 0), (841, 0), (841, 594), (0, 594)], close=True)
    for x0, y0, x1, y1 in [
        (600, 494, 841, 494), (600, 519, 841, 519), (600, 544, 841, 544),
        (600, 569, 841, 569), (600, 594, 841, 594), (600, 494, 600, 594),
        (670, 494, 670, 544), (841, 494, 841, 594),
    ]:
        ma.add_line((x0, y0), (x1, y1))
    ma.add_text("MAIN SUBSTATION WIRING DIAGRAM", dxfattribs={"insert": (610, 552), "height": 7.0})
    ma.add_text("DWG NO", dxfattribs={"insert": (605, 527), "height": 3.5})
    ma.add_text("EL-TOP-01", dxfattribs={"insert": (680, 527), "height": 3.5})
    ma.add_text("SCALE", dxfattribs={"insert": (605, 502), "height": 3.5})
    ma.add_text("1:200", dxfattribs={"insert": (680, 502), "height": 3.5})
    fa = tmp_path / "v6_18a.dxf"
    da.saveas(fa)
    tba = (_run_cli("inspect", fa, "--json")[3] or {}).get("inspect", {}).get("title_block") or {}
    assert tba.get("drawing_no") == "EL-TOP-01"

    # DIN German
    db = ezdxf.new("R2007")
    mb = db.modelspace()
    mb.add_lwpolyline([(0, 0), (841, 0), (841, 594), (0, 594)], close=True)
    for x0, y0, x1, y1 in [
        (600, 0, 841, 0), (600, 25, 841, 25), (600, 50, 841, 50),
        (600, 75, 841, 75), (600, 0, 600, 75), (690, 0, 690, 50), (841, 0, 841, 75),
    ]:
        mb.add_line((x0, y0), (x1, y1))
    mb.add_text("PUMPENHAUS GRUNDRISS", dxfattribs={"insert": (610, 56), "height": 6.0})
    mb.add_text("Zeichnungs-Nr.", dxfattribs={"insert": (605, 32), "height": 3.5})
    mb.add_text("DE-405", dxfattribs={"insert": (700, 32), "height": 3.5})
    mb.add_text("Maßstab", dxfattribs={"insert": (605, 8), "height": 3.5})
    mb.add_text("1:50", dxfattribs={"insert": (700, 8), "height": 3.5})
    fb = tmp_path / "v6_18b.dxf"
    db.saveas(fb)
    tbb = (_run_cli("inspect", fb, "--json")[3] or {}).get("inspect", {}).get("title_block") or {}
    assert tbb.get("drawing_no") == "DE-405" and tbb.get("scale") == "1:50"

    # Ablation check: MAIYULAO_DISABLE_DOMAIN_LEXICONS=1 disables domain lexicon matching
    tbb_ab = (_run_cli("inspect", fb, "--json", env_extra={"MAIYULAO_DISABLE_DOMAIN_LEXICONS": "1"})[3] or {}).get("inspect", {}).get("title_block") or {}
    assert tbb_ab.get("drawing_no") is None

    # JIS Japanese
    dj = ezdxf.new("R2007")
    mj = dj.modelspace()
    mj.add_lwpolyline([(0, 0), (841, 0), (841, 594), (0, 594)], close=True)
    for x0, y0, x1, y1 in [
        (600, 0, 841, 0), (600, 25, 841, 25), (600, 50, 841, 50),
        (600, 75, 841, 75), (600, 0, 600, 75), (690, 0, 690, 50), (841, 0, 841, 75),
    ]:
        mj.add_line((x0, y0), (x1, y1))
    mj.add_text("ポンプ室配管図", dxfattribs={"insert": (610, 56), "height": 6.0})
    mj.add_text("図番", dxfattribs={"insert": (605, 32), "height": 3.5})
    mj.add_text("JP-102", dxfattribs={"insert": (700, 32), "height": 3.5})
    mj.add_text("縮尺", dxfattribs={"insert": (605, 8), "height": 3.5})
    mj.add_text("1:100", dxfattribs={"insert": (700, 8), "height": 3.5})
    fj = tmp_path / "v6_18j.dxf"
    dj.saveas(fj)
    tbj = (_run_cli("inspect", fj, "--json")[3] or {}).get("inspect", {}).get("title_block") or {}
    assert tbj.get("drawing_no") == "JP-102" and tbj.get("scale") == "1:100"

    # 3-line borderless table + 2-line MCAD technical note
    dc = ezdxf.new("R2007")
    mc = dc.modelspace()
    for y in (200, 185, 125):
        mc.add_line((100, y), (340, y))
    for ri, row in enumerate([("编号", "型号", "数量"), ("P-01", "IS80-50", "2"), ("P-02", "IS100-65", "4"), ("V-01", "DN100", "8")]):
        y = 190 if ri == 0 else 172 - (ri - 1) * 16
        for ci, cell in enumerate(row):
            mc.add_text(cell, dxfattribs={"insert": (110 + ci * 80, y), "height": 4.0})
    mc.add_text("技术要求：", dxfattribs={"insert": (50, 80), "height": 4.0})
    mc.add_text("1. 未注圆角R3，锐边倒钝。", dxfattribs={"insert": (50, 70), "height": 3.5})
    fc = tmp_path / "v6_18c.dxf"
    dc.saveas(fc)
    insc = (_run_cli("inspect", fc, "--full", "--json")[3] or {}).get("inspect") or {}
    assert len(insc.get("grid_tables") or []) >= 1
    assert len(insc.get("design_notes") or []) >= 1


def test_v6_19_query_text_schema_invariant(tmp_path: Path):
    d = ezdxf.new("R2018")
    bk = d.blocks.new("PUMP")
    bk.add_text("VALVE_X", dxfattribs={"height": 5})
    d.modelspace().add_blockref("PUMP", (0, 0))
    fp = tmp_path / "v6_19.dxf"
    d.saveas(fp)
    _, _, _, qa = _run_cli("query", fp, "--text", "VALVE_X", "--json")
    _, _, _, qb = _run_cli("query", fp, "--text", "VALVE_X", "--block", "PUMP", "--json")
    assert "entities" in qa and "entities" in qb
    assert len(qa["entities"]) >= 1 and len(qb["entities"]) >= 1


def test_inspect_only_reports_missing_font_when_geometry_needs_text(tmp_path: Path):
    doc = ezdxf.new("R2010")
    font = "missing_synthetic_44a6.shx"
    doc.styles.add("Label", font=font)
    doc.modelspace().add_circle((0, 0), radius=5)
    geometry = tmp_path / "geometry.dxf"
    doc.saveas(geometry)
    info = _run_cli("inspect", geometry, "--json")[3]["inspect"]
    assert not info["missing_shx_fonts"]
    assert info["degraded"] is False

    block = doc.blocks.new("LabelBlock")
    block.add_text("label", dxfattribs={"style": "Label"})
    doc.modelspace().add_blockref("LabelBlock", (0, 0))
    annotated = tmp_path / "with_label.dxf"
    doc.saveas(annotated)
    info = _run_cli("inspect", annotated, "--json")[3]["inspect"]
    assert info["missing_shx_fonts"] == [font]
    assert "missing_shx_fonts(1)" in info["degraded_reasons"]


def test_v6_20_bundled_shx_auto_discovered_without_env(tmp_path: Path):
    buf = bytearray(b"AutoCAD-86 unifont 1.0\r\n\x1a")
    rb_g = bytes([0x00, 0x02, 0x08, 4, 2, 0x01, 0x0A, 3, 0x00, 0x02, 0x08, 0, 254, 0x01, 0x08, 0, 10, 0x02, 0x08, 6, 0, 0x00])
    info_blk = b"Custom\x00" + bytes([10, 2, 0, 0])
    buf.extend(struct.pack("<IH", 2, len(info_blk)) + info_blk + struct.pack("<HH", 132, len(rb_g)) + rb_g)
    (tmp_path / "local_custom.shx").write_bytes(bytes(buf))
    d = ezdxf.new("R2010")
    d.styles.add("S_LOC", font="local_custom.shx")
    d.modelspace().add_text("LOC=%%13225", dxfattribs={"height": 5, "style": "S_LOC"})
    fp = tmp_path / "v6_20.dxf"
    d.saveas(fp)
    _, _, _, ji = _run_cli("inspect", fp, "--json")
    ins = (ji or {}).get("inspect") or {}
    t20 = " ".join(t.get("text") or "" for t in (ins.get("texts") or []))
    assert "Φ(Ⅲ)25" in t20
    assert ins.get("rebar_font_inferred_by_name") is False
    assert not ins.get("missing_shx_fonts")


def test_v6_1_qa_closure_regressions(tmp_path: Path):
    """Permanent CI regression gate for v6.1 QA fixes (BOMB-1..10, multi-tile WIPEOUT, sandbox degraded_reasons)."""
    # 1. Multi-tile adjacent WIPEOUTs + inspect/query --text occlusion parity + MCP include_occluded
    dw = ezdxf.new("R2018", setup=True)
    mw = dw.modelspace()
    mw.add_text("TILED_SECRET", dxfattribs={"insert": (5, 10), "height": 5})
    mw.add_wipeout([(-5, -5), (30, -5), (30, 30), (-5, 30)])
    mw.add_wipeout([(30, -5), (120, -5), (120, 30), (30, 30)])
    mw.add_text("VISIBLE_TOP", dxfattribs={"insert": (5, 80), "height": 5})
    fw = tmp_path / "wipe_tiled.dxf"
    dw.saveas(fw)
    _, _, _, j_ins = _run_cli("inspect", fw, "--full", "--json")
    _, _, _, j_qt = _run_cli("query", fw, "--text", "TILED_SECRET", "--json")
    _, _, _, j_qt_inc = _run_cli("query", fw, "--text", "TILED_SECRET", "--include-occluded", "--json")
    assert "TILED_SECRET" not in [t["text"] for t in j_ins["inspect"]["texts"]]
    assert j_ins["inspect"].get("occluded_entities_count", 0) >= 1
    assert len(j_qt["entities"]) == 0
    assert len(j_qt_inc["entities"]) == 1

    # 2. Unconditional diff --tol 1.0 on 0.5 shift
    da = ezdxf.new("R2018")
    da.modelspace().add_lwpolyline([(0, 0), (100, 0), (100, 60), (0, 60)], close=True)
    db = ezdxf.new("R2018")
    db.modelspace().add_lwpolyline([(0.5, 0), (100.5, 0), (100.5, 60), (0.5, 60)], close=True)
    fa, fb = tmp_path / "da.dxf", tmp_path / "db.dxf"
    da.saveas(fa)
    db.saveas(fb)
    _, _, _, jd = _run_cli("diff", fa, fb, "--tol", "1.0", "--json")
    assert jd["changes"] == []

    # 3. scale_zones Even-Odd net area subtraction (100 - 20 = 80 m²) & outer border isolation
    dsz = ezdxf.new("R2018", setup=True)
    dsz.header["$INSUNITS"] = 4
    msz = dsz.modelspace()
    msz.add_lwpolyline([(-2000, -3000), (55000, -3000), (55000, 25000), (-2000, 25000)], close=True)  # sheet border
    msz.add_lwpolyline([(0, 0), (10000, 0), (10000, 10000), (0, 10000)], close=True)
    msz.add_lwpolyline([(2000, 2000), (6472.136, 2000), (6472.136, 6472.136), (2000, 6472.136)], close=True)
    for i in range(4):
        msz.add_linear_dim(base=(0, -300 * (i + 1)), p1=(0, 0), p2=(10000, 0), dimstyle="Standard", override={"dimlfac": 1.0, "dimtxt": 200}).render()
    msz.add_lwpolyline([(30000, 0), (50000, 0), (50000, 20000), (30000, 20000)], close=True)
    for i in range(2):
        msz.add_linear_dim(base=(30000, -500 * (i + 1)), p1=(30000, 0), p2=(50000, 0), dimstyle="Standard", override={"dimlfac": 0.1, "dimtxt": 200}).render()
    fsz = tmp_path / "sz_hole.dxf"
    dsz.saveas(fsz)
    _, _, _, jsz = _run_cli("measure", fsz, "--json")
    zones = jsz.get("scale_zones") or []
    assert len(zones) == 2
    assert zones[0]["net_area_m2"] == pytest.approx(80.0, rel=1e-3)
    assert zones[1]["net_area_m2"] == pytest.approx(4.0, rel=1e-3)

    # 4. Conflicting global unit notes on $INSUNITS=4 fail closed (null m² + conflicting_unit_notes)
    dc = ezdxf.new("R2018", setup=True)
    dc.header["$INSUNITS"] = 4
    mc = dc.modelspace()
    mc.add_lwpolyline([(0, 0), (10, 0), (10, 10), (0, 10)], close=True)
    for p1, p2, base, ang in [((0, 0), (10, 0), (0, -1), 0), ((0, 0), (0, 10), (-1, 0), 90)]:
        mc.add_linear_dim(base=base, p1=p1, p2=p2, angle=ang, dimstyle="Standard", override={"dimtxt": 0.3}).render()
    mc.add_mtext("总说明：本图尺寸均以米计。", dxfattribs={"insert": (0, 14), "char_height": 0.4})
    mc.add_mtext("补充说明：全图尺寸均以毫米计。", dxfattribs={"insert": (0, 17), "char_height": 0.4})
    fc = tmp_path / "conflict_units.dxf"
    dc.saveas(fc)
    _, _, _, jc = _run_cli("measure", fc, "--json")
    assert jc.get("total_net_area_m2") is None
    assert jc.get("header_insunits_area_m2") is None
    assert jc.get("area_m2_unavailable_reason") == "conflicting_unit_notes"

    # 5. Parallel double-line open wall with --gap-tol 250 emits gap_snapped_count=0 & gross=0
    dp = ezdxf.new("R2018")
    dp.header["$INSUNITS"] = 4
    dp.modelspace().add_line((0, 0), (5000, 0))
    dp.modelspace().add_line((0, 200), (5000, 200))
    fp_par = tmp_path / "parallel.dxf"
    dp.saveas(fp_par)
    _, _, _, jp = _run_cli("measure", fp_par, "--gap-tol", "250", "--json")
    assert jp.get("total_gross_area") == 0.0
    assert jp.get("gap_snapped_count") == 0

    # 6. query --text vs query --text --block element schema invariance
    dq = ezdxf.new("R2018")
    bkq = dq.blocks.new("PUMP")
    bkq.add_text("VALVE_X", dxfattribs={"height": 5})
    dq.modelspace().add_blockref("PUMP", (0, 0))
    fq = tmp_path / "q_inv.dxf"
    dq.saveas(fq)
    _, _, _, qa = _run_cli("query", fq, "--text", "VALVE_X", "--json")
    _, _, _, qb = _run_cli("query", fq, "--text", "VALVE_X", "--block", "PUMP", "--json")
    assert type(qa["entities"][0]["handle"]) is type(qb["entities"][0]["handle"])
    assert sorted(qa["entities"][0].keys()) == sorted(qb["entities"][0].keys())

    # 7. XREF sandbox block emits `xref_blocked_by_sandbox(1)` in degraded_reasons
    sub = tmp_path / "sub_sbx"
    sub.mkdir()
    sec = tmp_path / "outside.dxf"
    ds = ezdxf.new("R2018")
    ds.modelspace().add_text("OUTSIDE_SECRET", dxfattribs={"height": 5})
    ds.saveas(sec)
    dh = ezdxf.new("R2018")
    dh.add_xref_def(filename="../outside.dxf", name="XOUT")
    dh.modelspace().add_blockref("XOUT", (0, 0))
    fh = sub / "host.dxf"
    dh.saveas(fh)
    _, _, _, jh = _run_cli("inspect", fh, "--json")
    assert jh["inspect"]["degraded"] is True
    assert any("xref_blocked_by_sandbox" in r for r in jh["inspect"].get("degraded_reasons") or [])


def test_v6_2_qa_closure_regressions(tmp_path: Path):
    """Permanent CI regression gate for v6.2 QA fixes (P0-A/B, P1-C..G)."""
    # 1. GB unit note with topic header ("图中尺寸单位高程、桩号以m计，其余均以cm计") + coordinate note
    d1 = ezdxf.new("R2018", setup=True)
    d1.header["$INSUNITS"] = 4
    m1 = d1.modelspace()
    m1.add_lwpolyline([(0, 0), (1000, 0), (1000, 1000), (0, 1000)], close=True)
    for i in range(2):
        m1.add_linear_dim(
            base=(0, -80 * (i + 1)), p1=(0, 0), p2=(1000, 0), dimstyle="Standard", override={"dimtxt": 25}
        ).render()
    m1.add_mtext("说明：\\P1、图中尺寸单位高程、桩号以m计，其余均以cm计；", dxfattribs={"insert": (0, 1200), "char_height": 25})
    f1 = tmp_path / "v62_gb_note.dxf"
    d1.saveas(f1)
    _, _, _, j1 = _run_cli("measure", f1, "--json")
    assert j1["total_net_area_m2"] == pytest.approx(100.0, rel=1e-3)

    d1b = ezdxf.new("R2018", setup=True)
    d1b.header["$INSUNITS"] = 0
    m1b = d1b.modelspace()
    m1b.add_lwpolyline([(0, 0), (2000, 0), (2000, 1000), (0, 1000)], close=True)
    for i in range(2):
        m1b.add_linear_dim(
            base=(0, -80 * (i + 1)), p1=(0, 0), p2=(2000, 0), dimstyle="Standard", override={"dimtxt": 40}
        ).render()
    m1b.add_mtext("1. 本图坐标、高程均以m计，其余结构尺寸均以mm计。", dxfattribs={"insert": (0, 1300), "char_height": 40})
    f1b = tmp_path / "v62_coord_note.dxf"
    d1b.saveas(f1b)
    _, _, _, j1b = _run_cli("measure", f1b, "--json")
    assert j1b["total_net_area_m2"] == pytest.approx(2.0, rel=1e-3)

    # 2. scale_zones honors text-declared cm unit over $INSUNITS=4
    d2 = ezdxf.new("R2018", setup=True)
    d2.header["$INSUNITS"] = 4
    m2 = d2.modelspace()
    m2.add_mtext("总说明：本图尺寸均以厘米计。", dxfattribs={"insert": (0, 2500), "char_height": 40})
    m2.add_lwpolyline([(0, 0), (1000, 0), (1000, 1000), (0, 1000)], close=True)
    for i in range(3):
        m2.add_linear_dim(base=(0, -100 * (i + 1)), p1=(0, 0), p2=(1000, 0), override={"dimlfac": 1.0, "dimtxt": 30}).render()
    m2.add_lwpolyline([(4000, 0), (6000, 0), (6000, 2000), (4000, 2000)], close=True)
    for i in range(2):
        m2.add_linear_dim(base=(4000, -100 * (i + 1)), p1=(4000, 0), p2=(6000, 0), override={"dimlfac": 0.1, "dimtxt": 30}).render()
    f2 = tmp_path / "v62_sz_cm.dxf"
    d2.saveas(f2)
    _, _, _, j2 = _run_cli("measure", f2, "--json")
    sz2 = j2.get("scale_zones") or []
    assert len(sz2) == 2
    assert sz2[0]["net_area_m2"] == pytest.approx(100.0, rel=1e-3)
    assert sz2[1]["net_area_m2"] == pytest.approx(4.0, rel=1e-3)

    # 3. Double-pinch holes + interior T-partition wall (degree-3 vertices) keeps net=18000.0
    d3 = ezdxf.new("R2018", setup=True)
    m3 = d3.modelspace()
    for a, b in [
        ((0, 0), (50, 0)), ((50, 0), (100, 0)), ((100, 0), (200, 0)),
        ((200, 0), (200, 100)),
        ((200, 100), (100, 100)), ((100, 100), (50, 100)), ((50, 100), (0, 100)),
        ((0, 100), (0, 0)),
        ((50, 0), (50, 100)),
        ((100, 0), (120, 25)), ((120, 25), (100, 50)), ((100, 50), (80, 25)), ((80, 25), (100, 0)),
        ((100, 50), (120, 75)), ((120, 75), (100, 100)), ((100, 100), (80, 75)), ((80, 75), (100, 50)),
    ]:
        m3.add_line(a, b)
    f3 = tmp_path / "v62_twall_pinch.dxf"
    d3.saveas(f3)
    _, _, _, j3 = _run_cli("measure", f3, "--json")
    assert j3["total_net_area"] == pytest.approx(18000.0, abs=1.0)

    # 4. Tiny corner WIPEOUT patches (<0.05% coverage) must NOT erase 100x100 room
    d4 = ezdxf.new("R2018", setup=True)
    m4 = d4.modelspace()
    m4.add_lwpolyline([(0, 0), (100, 0), (100, 100), (0, 100)], close=True)
    for px, py in [(0, 0), (100, 0), (100, 100), (0, 100), (50, 50)]:
        m4.add_wipeout([(px - 0.5, py - 0.5), (px + 0.5, py - 0.5), (px + 0.5, py + 0.5), (px - 0.5, py + 0.5)])
    f4 = tmp_path / "v62_tiny_wipeouts.dxf"
    d4.saveas(f4)
    _, _, _, j4 = _run_cli("measure", f4, "--json")
    assert j4["total_gross_area"] == pytest.approx(10000.0, abs=1.0)

    # 5. Legal in-sandbox sibling XREF loads & annotate/diff propagate xref_blocked_by_sandbox
    proj = tmp_path / "proj_sib"
    (proj / "sub").mkdir(parents=True)
    (proj / "shared").mkdir(parents=True)
    dg = ezdxf.new("R2018"); dg.modelspace().add_text("SIBLING_OK", dxfattribs={"insert": (10, 10), "height": 5}); dg.saveas(proj / "shared" / "grid.dxf")
    dc = ezdxf.new("R2018"); dc.add_xref_def("../shared/grid.dxf", "GRID_X"); dc.modelspace().add_blockref("GRID_X", (0, 0)); dc.saveas(proj / "sub" / "child.dxf")
    dh = ezdxf.new("R2018"); dh.add_xref_def("sub/child.dxf", "CHILD_X"); dh.modelspace().add_blockref("CHILD_X", (0, 0)); dh.saveas(proj / "host.dxf")
    _, _, _, jq_sib = _run_cli("query", proj / "host.dxf", "--type", "ANY_TEXT", "--json")
    assert "SIBLING_OK" in [e.get("text") for e in (jq_sib or {}).get("entities") or []]

    sub_b = tmp_path / "sub_blk"; sub_b.mkdir()
    d_out = ezdxf.new("R2018"); d_out.modelspace().add_circle((10, 10), 5); d_out.saveas(tmp_path / "ext_blk.dxf")
    d_bh = ezdxf.new("R2018"); d_bh.add_xref_def("../ext_blk.dxf", "EBLK"); d_bh.modelspace().add_blockref("EBLK", (0, 0)); d_bh.modelspace().add_line((0, 0), (10, 0))
    f_bh = sub_b / "host.dxf"; d_bh.saveas(f_bh)
    _, _, _, j_ann = _run_cli("annotate", f_bh, "-o", tmp_path / "ann.dxf", "--note", "1,1,chk", "--json")
    assert any("xref_blocked_by_sandbox" in r for r in (j_ann or {}).get("degraded_reasons") or [])

    # 6. 2-line numbered technical note + German ATTRIB lexicon ablation preserving BNF scale 1:25
    d6 = ezdxf.new("R2018", setup=True)
    bk = d6.blocks.new("TB_DE")
    bk.add_attdef("ZEICHNUNGSNUMMER", (350, 20), dxfattribs={"height": 4.0, "prompt": "Zeichnungs-Nr."})
    bk.add_attdef("MASSTAB", (350, 10), dxfattribs={"height": 4.0, "prompt": "Massstab"})
    d6.modelspace().add_lwpolyline([(0, 0), (420, 0), (420, 297), (0, 297)], close=True)
    br = d6.modelspace().add_blockref("TB_DE", (0, 0))
    br.add_attrib("ZEICHNUNGSNUMMER", "DIN-999", (350, 20), dxfattribs={"height": 4.0})
    br.add_attrib("MASSTAB", "1:25", (350, 10), dxfattribs={"height": 4.0})
    d6.modelspace().add_mtext("1. 未注圆角R3\\P2. 去毛刺锐边", dxfattribs={"insert": (40, 220), "char_height": 5.0})
    f6 = tmp_path / "v62_note_ablation.dxf"
    d6.saveas(f6)
    _, _, _, j6_on = _run_cli("inspect", f6, "--json", env_extra={"MAIYULAO_DISABLE_DOMAIN_LEXICONS": "0"})
    _, _, _, j6_off = _run_cli("inspect", f6, "--json", env_extra={"MAIYULAO_DISABLE_DOMAIN_LEXICONS": "1"})
    assert len(j6_on["inspect"]["design_notes"]) >= 1
    assert j6_on["inspect"]["title_block"]["drawing_no"] == "DIN-999"
    assert j6_off["inspect"]["title_block"]["drawing_no"] is None
    assert j6_off["inspect"]["title_block"]["scale"] == "1:25"


