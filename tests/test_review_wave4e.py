"""Regression tests for Wave 4E — Issue #5 remaining Medium/Low items (#5.5–#5.31)."""
from __future__ import annotations

import json
import os
import re
import subprocess
import xml.etree.ElementTree as ET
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


def _run_cli(*args: str, check: bool = True, env: dict | None = None) -> subprocess.CompletedProcess[str]:
    merged_env = os.environ.copy()
    if env:
        merged_env.update(env)
    proc = subprocess.run(
        [_cad_bin(), *args],
        capture_output=True,
        text=True,
        check=False,
        env=merged_env,
    )
    if check and proc.returncode != 0:
        raise AssertionError(
            f"CLI failed (rc={proc.returncode}): {args}\nSTDOUT:\n{proc.stdout}\nSTDERR:\n{proc.stderr}"
        )
    return proc


def _run_json(*args: str) -> dict:
    proc = _run_cli(*args)
    return json.loads(proc.stdout)


def test_5_5_rotated_acad_table_bbox_matches_cells_and_inspect(tmp_path: Path) -> None:
    """#5.5: Rotated ACAD_TABLE query bbox matches ACAD_TABLE_CELL bounds and inspect bbox."""
    dxf = tmp_path / "rot_table.dxf"
    base_doc = ezdxf.new("R2010")
    base_doc.saveas(dxf)
    raw = dxf.read_text(encoding="utf-8")
    table_dxf = "\n".join([
        "  0", "ACAD_TABLE",
        "  5", "9999",
        "330", "1F",
        "100", "AcDbEntity",
        "  8", "0",
        "100", "AcDbBlockReference",
        " 10", "10.0", " 20", "20.0", " 30", "0.0",
        "100", "AcDbTable",
        " 11", "0.0", " 21", "1.0", " 31", "0.0",
        " 91", "2", " 92", "2",
        "141", "10.0", "141", "10.0",
        "142", "50.0", "142", "50.0",
        "171", "1", "  1", "R0C0",
        "171", "1", "  1", "R0C1",
        "171", "1", "  1", "R1C0",
        "171", "1", "  1", "R1C1",
        "  0", "ENDSEC",
    ])
    # Replace the ENTITIES section ENDSEC
    ent_idx = raw.index("ENTITIES")
    end_idx = raw.index("ENDSEC", ent_idx)
    # Find the "  0\nENDSEC" or "0\nENDSEC" right before end_idx
    line_start = raw.rfind("\n", 0, raw.rfind("\n", 0, end_idx))
    patched = raw[: line_start + 1] + table_dxf + raw[end_idx + len("ENDSEC") :]
    dxf.write_text(patched, encoding="utf-8")

    q_tbl = _run_json("query", str(dxf), "--type", "ACAD_TABLE", "--json")
    q_cells = _run_json("query", str(dxf), "--type", "ACAD_TABLE_CELL", "--json")
    insp = _run_json("inspect", str(dxf), "--json")
    insp_bb = insp.get("inspect", insp)["bbox"]
    assert q_tbl["total"] == 1
    assert q_cells["total"] == 4
    tbb = q_tbl["entities"][0]["bbox"]
    # Rotated 90 deg CCW: horizontal along +Y (len 100 -> y in [20, 120]), rows along +X (len 20 -> x in [10, 30])
    assert abs(tbb[0] - 10.0) < 0.5 and abs(tbb[2] - 30.0) < 0.5
    assert abs(tbb[1] - 20.0) < 0.5 and abs(tbb[3] - 120.0) < 0.5
    assert abs(insp_bb["xmin"] - tbb[0]) < 0.5 and abs(insp_bb["xmax"] - tbb[2]) < 0.5
    assert abs(insp_bb["ymin"] - tbb[1]) < 0.5 and abs(insp_bb["ymax"] - tbb[3]) < 0.5


def test_5_6_audit_nested_layer0_dim_inherits_outer_insert_layer(tmp_path: Path) -> None:
    """#5.6: Nested block 0-layer DIMENSION inherits outer INSERT layer A-DIMS in audit."""
    dxf = tmp_path / "nested_dim.dxf"
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4
    doc.layers.add("A-DIMS")

    blk_y = doc.blocks.new("BLK_Y")
    dim = blk_y.add_linear_dim(base=(50, 20), p1=(0, 0), p2=(100, 0), text="250", dxfattribs={"layer": "0"})
    dim.render()

    blk_x = doc.blocks.new("BLK_X")
    blk_x.add_blockref("BLK_Y", (0, 0), dxfattribs={"layer": "0"})

    msp = doc.modelspace()
    msp.add_blockref("BLK_X", (0, 0), dxfattribs={"layer": "A-DIMS"})
    doc.saveas(dxf)

    out = _run_json("audit", str(dxf), "--layer", "A-DIMS", "--json")
    assert out["total_dims"] >= 1
    assert any(a["layer"] == "A-DIMS" for a in out.get("dim_anomalies", []))


def test_5_7_gdt_per_unit_tolerance_not_concatenated_into_wrong_float(tmp_path: Path) -> None:
    """#5.7: TOLERANCE with 0.01/100 preserves raw 0.01/100 instead of mangling into 0.011."""
    dxf = tmp_path / "tol_per_unit.dxf"
    doc = ezdxf.new("R2018", setup=True)
    msp = doc.modelspace()
    msp.add_line((0, 0), (60, 40))
    msp.new_entity(
        "TOLERANCE",
        dxfattribs={"insert": (10, 20, 0), "content": r"{\Fgdt;c}%%v0.01/100%%vA"},
    )
    doc.saveas(dxf)

    png = tmp_path / "tol.png"
    labels = tmp_path / "labels.json"
    _run_json("render", str(dxf), "-o", str(png), "--labels-json", str(labels), "--json")
    data = json.loads(labels.read_text(encoding="utf-8"))
    texts = [lbl["text"] for lbl in data.get("labels", [])]
    assert any("0.01/100" in t for t in texts), f"Expected 0.01/100 in {texts}"
    assert not any("0.011" in t for t in texts), f"Unexpected mangled 0.011 in {texts}"


def test_5_9_svg_escape_xml_strips_u_ffff_for_well_formed_xml(tmp_path: Path) -> None:
    """#5.9: TEXT containing U+FFFF produces well-formed XML 1.0 SVG."""
    dxf = tmp_path / "uffff.dxf"
    doc = ezdxf.new("R12")
    msp = doc.modelspace()
    msp.add_line((0, 0), (100, 0))
    msp.add_line((0, 0), (0, 50))
    msp.add_text(r"A\U+FFFFB", dxfattribs={"height": 5.0, "insert": (10, 20)})
    doc.saveas(dxf)

    svg = tmp_path / "uffff.svg"
    _run_json("render", str(dxf), "--out", str(svg), "--json")
    # Must parse cleanly as strict XML 1.0
    tree = ET.parse(svg)
    assert tree.getroot().tag.endswith("svg")


def test_5_10_svg_giant_circle_local_crop_not_clamped_offscreen(tmp_path: Path) -> None:
    """#5.10: Giant circle r=10000 in local --bbox crop emits clipped path, not clamped cx=-100000."""
    dxf = tmp_path / "bigcircle.dxf"
    doc = ezdxf.new("R12")
    msp = doc.modelspace()
    msp.add_circle((0, 0), 10000.0)
    doc.saveas(dxf)

    svg = tmp_path / "bigcircle.svg"
    _run_json(
        "render",
        str(dxf),
        "--out",
        str(svg),
        "--bbox",
        "9990,-10,10010,10",
        "--max-px",
        "1200",
        "--json",
    )
    content = svg.read_text(encoding="utf-8")
    assert 'cx="-100000"' not in content
    assert "<path " in content


def test_5_11_tiles_epsg_4610_and_4214_geodata_degrees_not_meters(tmp_path: Path) -> None:
    """#5.11: --epsg 4610 / 4214 with GeoData treat reference point as geographic degrees."""
    dxf = tmp_path / "geo.dxf"
    # Minimal R2010 DXF with GEODATA object referencing (116, 40)
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 6  # meters
    msp = doc.modelspace()
    msp.add_line((0, 0), (100, 100))
    msp.add_line((0, 100), (100, 0))
    geodata = msp.new_geodata()
    geodata.dxf.coordinate_type = 2
    geodata.dxf.design_point = (0, 0, 0)
    geodata.dxf.reference_point = (116, 40, 0)
    geodata.dxf.horizontal_unit_scale = 1.0
    geodata.dxf.north_direction = (0, 1)
    doc.saveas(dxf)

    for epsg in ("4610", "4214"):
        out_dir = tmp_path / f"tiles_{epsg}"
        _run_json(
            "render",
            str(dxf),
            "--tiles",
            "--format",
            "geojson",
            "--epsg",
            epsg,
            "--out",
            str(out_dir),
            "--json",
        )
        gj_files = list(out_dir.glob("*.geojson"))
        assert gj_files, f"Expected geojson output in {out_dir}"
        gj = json.loads(gj_files[0].read_text(encoding="utf-8"))
        coords = []
        for feat in gj.get("features", []):
            geom = feat.get("geometry", {})
            c = geom.get("coordinates", [])
            if geom.get("type") == "LineString":
                coords.extend(c)
            elif geom.get("type") == "MultiLineString":
                for line in c:
                    coords.extend(line)
        assert coords, "Expected projected coordinates"
        lons = [pt[0] for pt in coords]
        lats = [pt[1] for pt in coords]
        # 100m at lat 40° is ~0.0012 deg, NEVER 100 degrees!
        assert 115.99 <= min(lons) and max(lons) <= 116.02, f"EPSG:{epsg} bad lons: {lons}"
        assert 39.99 <= min(lats) and max(lats) <= 40.02, f"EPSG:{epsg} bad lats: {lats}"


def test_5_12_health_identity_bbox_matches_unfiltered() -> None:
    """#5.12: Identity --bbox produces identical health visible_entities & findings as unfiltered audit."""
    dwg = PUBLIC_DWGS / "canteen.dwg"
    assert dwg.exists()
    base = _run_json("audit", str(dwg), "--json")
    ident = _run_json("audit", str(dwg), "--bbox=-1e12,-1e12,1e12,1e12", "--json")
    assert ident["health"]["visible_entities"] == base["health"]["visible_entities"]
    base_codes = sorted(f["code"] for f in base["health"]["findings"])
    ident_codes = sorted(f["code"] for f in ident["health"]["findings"])
    assert ident_codes == base_codes


def test_5_13_inspect_elicitation_surfaces_missing_xrefs(tmp_path: Path) -> None:
    """#5.13: build_scene_summary_view reads real xref_status schema (`found: false`) for elicitation."""
    dxf = tmp_path / "host_missing_xref.dxf"
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4
    xr = doc.blocks.new("MISSING_GRID_XR")
    xr.block.dxf.flags |= 4  # XREF flag
    xr.block.dxf.xref_path = "nonexistent_grid_ref.dwg"
    msp = doc.modelspace()
    msp.add_line((0, 0), (100, 0))
    msp.add_blockref("MISSING_GRID_XR", (0, 0))
    doc.saveas(dxf)

    out = _run_json("inspect", str(dxf), "--json")
    insp = out.get("inspect", out)
    missing_xrefs = [x["block_name"] for x in insp.get("xref_status", []) if not x.get("found")]
    assert "MISSING_GRID_XR" in missing_xrefs, f"Expected MISSING_GRID_XR in {insp.get('xref_status')}"
    questions = insp.get("elicitation", {}).get("questions", [])
    asset_q = next((q for q in questions if q.get("id") == "missing_assets_or_encoding"), None)
    assert asset_q is not None, f"Expected missing_assets_or_encoding in {questions}"
    ev = asset_q.get("evidence_summary", "")
    assert "XREF" in ev or "MISSING_GRID_XR" in ev, f"Expected XREF in evidence: {ev}"


def test_5_14_autolisp_quoted_lambda_repeat_function_div_minmax(tmp_path: Path) -> None:
    """#5.14: AutoLISP supports '(lambda ...), REPEAT, FUNCTION, unary (/ 5)==5, integer MIN/MAX."""
    dxf = tmp_path / "tiny.dxf"
    doc = ezdxf.new("R12")
    doc.modelspace().add_line((0, 0), (10, 0))
    doc.saveas(dxf)

    cases = [
        ("(mapcar '(lambda (x) (* x 2)) '(1 2 3))", [2, 4, 6]),
        ("(apply '(lambda (a b) (+ a b)) '(1 2))", 3),
        ("(progn (setq s 0) (repeat 4 (setq s (+ s 3))) s)", 12),
        ("(apply (function +) '(10 20 30))", 60),
        ("(/ 5)", 5),
        ("(min 3 1 2)", 1),
        ("(max 3 7 2)", 7),
    ]
    for expr, expected in cases:
        out = _run_json("audit", str(dxf), "--json", "--lisp", expr)
        lp = out["lisp_probe"]
        assert lp["ok"] is True, f"Expr {expr} failed: {lp}"
        assert lp["value"] == expected, f"Expr {expr}: got {lp['value']!r}, expected {expected!r}"
        if isinstance(expected, int):
            assert isinstance(lp["value"], int), f"Expr {expr} returned float {lp['value']!r}"


def test_5_15_standards_where_prop_matches_dxf_entity_type_name(tmp_path: Path) -> None:
    """#5.15: compliance rule where_prop entity_type=['POLYLINE'] matches DXF POLYLINE."""
    dxf = tmp_path / "poly.dxf"
    doc = ezdxf.new("R12")
    doc.modelspace().add_polyline2d([(0, 0), (10, 0), (10, 10)])
    doc.saveas(dxf)

    std = tmp_path / "std.toml"
    std.write_text(
        '[[compliance_rules]]\n'
        'id = "P1"\n'
        'target = "polyline_count"\n'
        'max = 0\n'
        'where_prop = { entity_type = ["POLYLINE"] }\n',
        encoding="utf-8",
    )
    out = _run_json("audit", str(dxf), "--standards", str(std), "--json")
    rules = out.get("standards_audit", {}).get("compliance_rule_results", [])
    p1 = next(r for r in rules if r["id"] == "P1")
    assert p1["status"] == "violated"
    assert p1["observed_number"] == 1.0


def test_5_19_missing_shape_shx_reports_degraded_and_unsupported(tmp_path: Path) -> None:
    """#5.19: SHAPE with missing SHX font marks degraded and unsupported SHAPE instead of guessing ltypeshp."""
    dwg = PUBLIC_DWGS / "sample_AC1015.dwg"
    assert dwg.exists()
    svg = tmp_path / "shape.svg"
    out = _run_json(
        "render",
        str(dwg),
        "--bbox",
        "14,-21.5,16.5,-19.2",
        "--out",
        str(svg),
        "--json",
    )
    assert out["degraded"] is True
    assert "SHAPE" in out.get("unsupported_kinds", [])


def test_5_20_allow_scale_help_matches_implementation() -> None:
    """#5.20: CLI query --help documents 0.25x..4.0x matching symbol_match implementation."""
    proc = _run_cli("query", "--help")
    assert "0.25x..4.0x" in proc.stdout
    assert "0.5x..2.0x" not in proc.stdout


def test_5_23_csv_export_neutralizes_formula_prefixes(tmp_path: Path) -> None:
    """#5.23: CSV export prepends apostrophe to =, +, -, @ cells and quotes bare \\r."""
    dxf = tmp_path / "formula_layers.dxf"
    dxf.write_text(
        "\n".join([
            "0", "SECTION", "2", "ENTITIES",
            "0", "LINE", "8", '=HYPERLINK("http://example.invalid/x";"open")',
            "10", "0", "20", "0", "11", "10", "21", "0",
            "0", "LINE", "8", "@SUM(1+1)",
            "10", "0", "20", "10", "11", "10", "21", "10",
            "0", "LINE", "8", "0",
            "10", "0", "20", "20", "11", "10", "21", "20",
            "0", "ENDSEC", "0", "EOF",
        ]) + "\n",
        encoding="utf-8",
    )

    csv_dir = tmp_path / "csv_out"
    _run_json("measure", str(dxf), "--csv-dir", str(csv_dir), "--json")
    layers_csv = (csv_dir / "layers.csv").read_text(encoding="utf-8-sig")
    assert "'@SUM(1+1)" in layers_csv
    assert "\"'=HYPERLINK(" in layers_csv


def test_5_24_concurrent_cad_trace_jsonl_atomic_lines(tmp_path: Path) -> None:
    """#5.24: Concurrent processes writing CADPEEK_TRACE_JSONL produce 100% valid JSONL lines."""
    dwg = PUBLIC_DWGS / "title_block-iso.dwg"
    assert dwg.exists()
    trace_file = tmp_path / "trace.jsonl"
    env = os.environ.copy()
    env["CADPEEK_TRACE_JSONL"] = str(trace_file)
    procs = [
        subprocess.Popen(
            [_cad_bin(), "inspect", str(dwg), "--json"],
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            env=env,
        )
        for _ in range(6)
    ]
    for p in procs:
        assert p.wait(timeout=60) == 0
    lines = [ln for ln in trace_file.read_text(encoding="utf-8").splitlines() if ln.strip()]
    assert len(lines) >= 6
    for idx, ln in enumerate(lines):
        parsed = json.loads(ln)
        assert "node" in parsed, f"Invalid trace line {idx}: {ln}"


def test_5_28_catalog_search_unicode_casefold_snippet_contains_hit(tmp_path: Path) -> None:
    """#5.28: Substring catalog-search maps match range accurately when to_lowercase changes byte length."""
    cat_dir = tmp_path / "cat"
    cat_dir.mkdir()
    rec = {
        "file": str(tmp_path / "dummy.dxf"),
        "rel_path": "dummy.dxf",
        "ok": True,
        "title_block_fields": [],
        "tables": [],
        "design_notes": [],
        "texts": ["\u0130" * 100 + "抗渗混凝土" + "x" * 300],
    }
    (cat_dir / "catalog_search.jsonl").write_text(json.dumps(rec, ensure_ascii=False) + "\n", encoding="utf-8")

    out = _run_json("catalog-search", str(cat_dir), "抗渗混凝土", "--json")
    hits = out.get("results", [])
    assert len(hits) == 1
    assert "抗渗混凝土" in hits[0]["matched_snippet"]


def test_5_29_invalid_ancestor_rule_pack_reports_path_and_rule_pack_error(tmp_path: Path) -> None:
    """#5.29: Invalid ancestor .maiyulao-context.toml returns RULE_PACK_ERROR with file path."""
    proj = tmp_path / "proj"
    sub = proj / "sub"
    sub.mkdir(parents=True)
    ctx_file = proj / ".maiyulao-context.toml"
    ctx_file.write_text("not = = toml\n", encoding="utf-8")
    dxf = sub / "a.dxf"
    doc = ezdxf.new("R12")
    doc.modelspace().add_line((0, 0), (10, 0))
    doc.saveas(dxf)

    proc = _run_cli("inspect", str(dxf), "--json", check=False)
    assert proc.returncode != 0
    payload = json.loads(proc.stdout)
    assert payload["error_code"] == "RULE_PACK_ERROR"
    assert ".maiyulao-context.toml" in payload["message"]
    assert "rule pack" in payload.get("hint", "").lower() or ".maiyulao-context.toml" in payload.get("hint", "")


def test_5_31_pdf_ocg_export_has_single_contiguous_xref_subsection(tmp_path: Path) -> None:
    """#5.31: PDF export with OCG layers renumbers objects so xref has a single subsection starting at 0."""
    dwg = PUBLIC_DWGS / "canteen.dwg"
    assert dwg.exists()
    pdf_path = tmp_path / "out.pdf"
    _run_json("render", str(dwg), "-o", str(pdf_path), "--json")
    raw = pdf_path.read_bytes()
    m = re.search(rb"startxref\s+(\d+)\s+%%EOF", raw)
    assert m is not None, "Missing startxref"
    xref_pos = int(m.group(1))
    xref_slice = raw[xref_pos : raw.find(b"trailer", xref_pos)]
    subsection_headers = re.findall(rb"(?m)^(\d+)\s+(\d+)\s*$", xref_slice)
    assert len(subsection_headers) == 1, f"Expected 1 contiguous xref subsection, got {subsection_headers}"
    assert subsection_headers[0][0] == b"0"
