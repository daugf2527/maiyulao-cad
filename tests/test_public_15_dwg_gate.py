# -*- coding: utf-8 -*-
"""CI-ready 15-DWG license-clean public regression change-detection snapshot gate (MIT / Autodesk Public Samples only).

NOTE: `public_snapshot.json` is strictly a regression change-detection snapshot (NOT a correctness oracle).
Ground-truth correctness is verified independently by `scripts/eval/t5_oracle.py`,
`scripts/eval/metamorphic_real.py`, and `tests/test_p0_p1_runtime_audit_gate.py`.
"""

from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path

import pytest
import common

from cadpeek import (
    annotate_drawing,
    audit_drawing,
    crop_cad,
    diff_drawings,
    export_pdf,
    export_svg,
    extract_loops,
    inspect_cad,
    query_entities,
    stats_drawing,
)

PUBLIC_DIR = Path(__file__).resolve().parent / "fixtures" / "public_dwgs"
SNAPSHOT_JSON = PUBLIC_DIR / "public_snapshot.json"
NOTICES_MD = PUBLIC_DIR / "THIRD_PARTY_NOTICES.md"
RUST_BIN = Path(
    os.environ.get("CAD_BIN")
    or str(Path(__file__).resolve().parent.parent / "rust" / "cadpeek_rs" / "target" / "release" / "maiyulao-cad")
)


def _run_cli(*args: str, timeout: int = 30) -> dict:
    if not RUST_BIN.is_file():
        pytest.skip(f"maiyulao-cad CLI binary not found at {RUST_BIN}")
    proc = subprocess.run([str(RUST_BIN), *args], capture_output=True, text=True, timeout=timeout)
    assert proc.returncode == 0, f"CLI failed ({proc.returncode}): {proc.stderr}\n{proc.stdout}"
    return json.loads(proc.stdout)


def test_public_dwgs_license_clean_and_manifest_complete():
    assert PUBLIC_DIR.is_dir(), f"Missing {PUBLIC_DIR}"
    assert NOTICES_MD.is_file(), f"Missing {NOTICES_MD}"
    assert SNAPSHOT_JSON.is_file(), f"Missing {SNAPSHOT_JSON}"

    dwgs = sorted(p.relative_to(PUBLIC_DIR).as_posix() for p in PUBLIC_DIR.rglob("*.dwg"))
    assert len(dwgs) == 15, f"Expected 15 public DWGs, got {len(dwgs)}: {dwgs}"

    # Zero GPLv3 libredwg contamination allowed under tests/
    bad_gpl = [p for p in (Path(__file__).resolve().parent).rglob("*") if "libredwg" in p.name.lower()]
    assert not bad_gpl, f"GPLv3 LibreDWG fixture forbidden in public repo: {bad_gpl}"


def test_public_15_dwgs_match_regression_snapshot(tmp_path: Path):
    """Change-detection regression snapshot (field updates require independent oracle/protocol evidence)."""
    snapshot = json.loads(SNAPSHOT_JSON.read_text(encoding="utf-8"))
    entries = snapshot["files"]
    assert len(entries) == 15
    assert sorted(e["file"] for e in entries) == sorted(p.relative_to(PUBLIC_DIR).as_posix() for p in PUBLIC_DIR.rglob("*.dwg"))

    by_name = {e["file"]: e for e in entries}
    for rel, exp in by_name.items():
        dwg = PUBLIC_DIR / rel
        assert dwg.is_file(), f"Missing public DWG: {dwg}"

        ins = inspect_cad(dwg)
        assert (ins.get("probe") or {}).get("version_code") == exp["version_code"], rel
        assert ins.get("active_layout") == exp["active_layout"], rel
        assert ins.get("visible_entities") == exp["visible_entities"], rel
        assert ins.get("texts_total", len(ins.get("texts") or [])) == exp["texts_count"], rel
        assert (ins.get("bbox") is not None) == exp["has_bbox"], rel
        assert (ins.get("geodata") is not None) == exp["has_geodata"], rel
        assert (ins.get("title_block") is not None) == exp["has_title_block"], rel
        assert (ins.get("title_block") or {}).get("drawing_title") == exp["title_block_title"], rel
        if rel == "xref_office/new-office-layout-with-xref.dwg":
            pls = ins.get("paper_layouts_summary") or []
            assert any(
                p.get("name") == "ISO A3" and (p.get("title_block") or {}).get("drawing_title") == "Office Layout"
                for p in pls
            ), f"Expected ISO A3 title block isolated in paper_layouts_summary: {pls}"

        st = stats_drawing(dwg)
        lp = extract_loops(dwg, include_vertices=False, limit=50)
        aud = audit_drawing(dwg)
        if any(r.startswith("acis_region_geometry_omitted(") for r in st["degraded_reasons"]):
            assert st["total_net_area"] is lp["total_net_area"] is aud["total_net_area_cad"] is None, rel
            assert st["total_gross_area_lower_bound"] == pytest.approx(exp["total_gross_area"], rel=1e-3), rel
        else:
            net_stats = common.quantity(st, "total_net_area")
            net_loops = common.quantity(lp, "total_net_area")
            net_audit = common.quantity(aud, "total_net_area_cad")
            gross_stats = common.quantity(st, "total_gross_area")
            gross_loops = common.quantity(lp, "total_gross_area")
            gross_audit = common.quantity(aud, "total_gross_area_cad")

            assert net_stats == pytest.approx(exp["total_net_area"], rel=1e-3, abs=1e-2), rel
            assert gross_stats == pytest.approx(exp["total_gross_area"], rel=1e-3, abs=1e-2), rel
            assert net_stats <= gross_stats + 1e-2, f"{rel} net > gross"
            assert net_loops == pytest.approx(net_stats, rel=1e-4, abs=1e-2), f"{rel} measure!=loops net"
            assert net_audit == pytest.approx(net_stats, rel=1e-4, abs=1e-2), f"{rel} measure!=audit net"
            assert gross_loops == pytest.approx(gross_stats, rel=1e-4, abs=1e-2), f"{rel} measure!=loops gross"
            assert gross_audit == pytest.approx(gross_stats, rel=1e-4, abs=1e-2), f"{rel} measure!=audit gross"
        assert common.quantity(st, "total_linear_length") == pytest.approx(exp["total_linear_length"], rel=1e-3, abs=1e-2), rel
        assert aud.get("total_dims") == exp["audit_total_dims"], rel
        assert aud.get("drawing_regime") == exp["drawing_regime"], rel

        # 3.1 invariant: extents_bbox == union(query finite physical entities) within <= 1% of diagonal
        eb = ins.get("extents_bbox")
        if eb is not None:
            q_all = query_entities(dwg, limit=200000)
            phys = [
                e
                for e in (q_all.get("entities") or [])
                if e.get("etype") not in ("RAY", "XLINE", "ATTDEF", "STITCHED_TOKEN") and e.get("bbox")
            ]
            if phys:
                qmin_x = min(e["bbox"][0] for e in phys)
                qmin_y = min(e["bbox"][1] for e in phys)
                qmax_x = max(e["bbox"][2] for e in phys)
                qmax_y = max(e["bbox"][3] for e in phys)
                diag = max(((eb["xmax"] - eb["xmin"]) ** 2 + (eb["ymax"] - eb["ymin"]) ** 2) ** 0.5, 1e-6)
                dev = max(
                    abs(eb["xmin"] - qmin_x),
                    abs(eb["ymin"] - qmin_y),
                    abs(eb["xmax"] - qmax_x),
                    abs(eb["ymax"] - qmax_y),
                ) / diag
                assert dev <= 0.01, f"{rel} extents_bbox != union(query): dev={dev:.5f}"

        # 3.3 anti-overfitting gate: empty ISO title-block templates must not fabricate a title candidate
        if rel in ("title_block-iso.dwg", "xref_office/title-block.dwg"):
            tb = ins.get("title_block") or {}
            assert tb.get("drawing_title_candidate") is None, f"{rel} fabricated candidate: {tb}"

        # Self-diff stability
        self_diff = diff_drawings(dwg, dwg)
        assert self_diff.get("changes") == [], f"{rel} self-diff non-empty"

        if exp["has_bbox"]:
            out_jpg = tmp_path / f"{dwg.stem}.jpg"
            out_pdf = tmp_path / f"{dwg.stem}.pdf"
            out_svg = tmp_path / f"{dwg.stem}.svg"
            jpg_res = crop_cad(dwg, out_jpg, max_px=800, max_kb=100)
            pdf_res = export_pdf(dwg, out_pdf)
            svg_res = export_svg(dwg, out_svg, max_px=800)

            assert out_jpg.is_file() and 0 < out_jpg.stat().st_size <= 102_400, f"{rel} exceeded max_kb"
            assert out_pdf.is_file() and out_pdf.read_bytes().startswith(b"%PDF-"), f"{rel} invalid PDF"
            assert out_svg.is_file() and "<svg" in out_svg.read_text(encoding="utf-8", errors="ignore"), f"{rel} invalid SVG"

            # Cross-pipeline framed bbox conservation: crop == pdf == svg
            bb_jpg = jpg_res.get("bbox")
            bb_svg = svg_res.get("bbox")
            bb_pdf = (pdf_res.get("pages") or [{}])[0].get("bbox")
            assert bb_jpg and bb_svg and bb_pdf, f"{rel} missing bbox in render/svg/pdf"
            assert bb_jpg == pytest.approx(bb_svg, rel=1e-4, abs=1e-2), f"{rel} jpg!=svg bbox"
            assert bb_jpg == pytest.approx(bb_pdf, rel=1e-4, abs=1e-2), f"{rel} jpg!=pdf bbox"

            # Unpadded inspect.bbox stays strictly contained within padded render bbox
            ibb = ins["bbox"]
            assert bb_jpg[0] <= ibb["xmin"] + 1e-3 and bb_jpg[1] <= ibb["ymin"] + 1e-3, rel
            assert bb_jpg[2] >= ibb["xmax"] - 1e-3 and bb_jpg[3] >= ibb["ymax"] - 1e-3, rel

            # Query unbounded == --norm 0,0,1,1 invariance + bbox query returns entities
            q_py = query_entities(dwg, bbox=(ibb["xmin"], ibb["ymin"], ibb["xmax"], ibb["ymax"]), limit=50)
            assert q_py.get("total", 0) >= 1, f"{rel} query_entities returned 0"
            if RUST_BIN.is_file():
                q_all = _run_cli("query", str(dwg), "--json")
                q_norm = _run_cli("query", str(dwg), "--norm", "0,0,1,1", "--json")
                assert q_norm.get("total") == q_all.get("total") and q_all.get("total", 0) >= 1, f"{rel} norm!=query"

    # Cross-version invariance: AC1014 == AC1015 == AC1018 on geometry counts & net area;
    # AC1014 == AC1015 also matches on ASCII SAT 3DSOLID exploded wire length
    for metric in ("visible_entities", "texts_count", "dims_count", "total_net_area"):
        assert by_name["sample_AC1014.dwg"][metric] == by_name["sample_AC1015.dwg"][metric]
        assert by_name["sample_AC1015.dwg"][metric] == by_name["sample_AC1018.dwg"][metric]
    assert by_name["sample_AC1014.dwg"]["total_linear_length"] == by_name["sample_AC1015.dwg"]["total_linear_length"]

    d14_18 = diff_drawings(PUBLIC_DIR / "sample_AC1014.dwg", PUBLIC_DIR / "sample_AC1018.dwg")
    assert d14_18.get("ok") is True and isinstance(d14_18.get("changes"), list)


def test_public_native_dwg_annotate_and_xref_bbox(tmp_path: Path):
    src = PUBLIC_DIR / "lineweights.dwg"
    out_dwg = tmp_path / "annotated_lineweights.dwg"
    before = inspect_cad(src)
    res = annotate_drawing(
        src,
        out_dwg,
        notes=[{"x": 100.0, "y": 100.0, "message": "PUBLIC_GATE_NOTE"}],
    )
    assert res.get("ok") is True and out_dwg.is_file()
    after = inspect_cad(out_dwg)
    assert after["visible_entities"] > before["visible_entities"]
    assert any("PUBLIC_GATE_NOTE" in (t.get("text") or "") for t in after.get("texts") or [])

    # Ensure sparse title-block DWG does NOT clip left 85% (~420.25 x 296.09 A3 sheet)
    tb_dwg = PUBLIC_DIR / "xref_office" / "title-block.dwg"
    tb_ins = inspect_cad(tb_dwg, auto_rotate=False)
    assert tb_ins["bbox"]["width"] >= 400.0, f"title-block.dwg clipped: {tb_ins['bbox']}"


def test_public_dwg_bbox_and_any_text_parity_regressions():
    """Lock in fixes for HATCH arc bbox inflation, empty-REGION block bbox pull,
    sheet_bbox/extents_bbox fields, ACAD_TABLE_CELL ANY_TEXT parity, and non-zero TEXT bboxes."""
    ins_uae = inspect_cad(PUBLIC_DIR / "map-of-uae.dwg", layout="Model", auto_rotate=False)
    bb_uae = ins_uae["bbox"]
    assert 5000.0 <= bb_uae["xmin"] <= 5500.0
    assert 13500.0 <= bb_uae["xmax"] <= 14600.0
    assert 2000.0 <= bb_uae["ymin"] <= 2400.0
    assert 8800.0 <= bb_uae["ymax"] <= 9200.0
    assert ins_uae["sheet_bbox"] == ins_uae["bbox"]
    assert ins_uae["extents_bbox"] is not None

    ins_can = inspect_cad(PUBLIC_DIR / "canteen.dwg", layout="Model", auto_rotate=False)
    bb_can = ins_can["bbox"]
    assert 2000.0 <= bb_can["xmin"] <= 2300.0
    assert 93000.0 <= bb_can["xmax"] <= 94000.0

    ins_18 = inspect_cad(PUBLIC_DIR / "sample_AC1018.dwg", layout="Model", auto_rotate=False)
    q_18 = query_entities(PUBLIC_DIR / "sample_AC1018.dwg", layout="Model", types=["ANY_TEXT"], limit=500)
    assert len(ins_18["texts"]) == 75
    assert q_18["total"] == 75
    text_ents = [e for e in q_18["entities"] if e["etype"] in ("TEXT", "MTEXT")]
    assert text_ents and all(
        (e["bbox"][2] - e["bbox"][0]) > 0.0 and (e["bbox"][3] - e["bbox"][1]) > 0.0
        for e in text_ents
    )


@pytest.mark.parametrize("drawing", sorted(PUBLIC_DIR.rglob("*.dwg")), ids=lambda p: p.name)
def test_public_text_pages_match_inspect(drawing):
    view = _run_cli("inspect", str(drawing), "--full", "--fields", "texts", "--json")["inspect"]
    expected = [(t.get("handle"), t["text"]) for t in view.get("texts", [])]

    def query(offset, limit):
        return _run_cli("query", str(drawing), "--type", "ANY_TEXT", "--offset",
                        str(offset), "--limit", str(limit), "--json")

    whole = query(0, 100000)
    assert whole["total"] == len(expected)
    rows = []
    while len(rows) < len(expected):
        page = query(len(rows), 37)
        assert page["total"] == len(expected) and page["entities"]
        rows.extend(page["entities"])
        if len(rows) < len(expected):
            assert page["next_offset"] == len(rows)
    assert rows == whole["entities"]
    assert [(e["handle_hex"], e.get("text")) for e in rows] == expected


def test_local_blocks_and_paper_schedules_are_discoverable_from_model():
    drawing = str(PUBLIC_DIR / "blocks_and_tables_-_metric.dwg")
    model = _run_cli("inspect", drawing, "--layout", "Model", "--json")["inspect"]
    assert model["active_layout"] == "Model"
    assert model["xref_status"] == model["xrefs"] == []
    assert not model["native_tables"] and not model["grid_tables"] and not model.get("title_block")
    assert model["texts_total"] == 75
    paper, = model["paper_layouts_summary"]
    assert paper["name"] == "ISO A1"
    assert paper["title_block"]["drawing_title"] == "FLOOR PLANS"
    assert paper["native_tables_count"] == 2
    assert sorted(paper["native_table_titles"]) == ["DOOR SCHEDULE", "WINDOW SCHEDULE"]
    hint, = model["other_layouts"]
    assert hint["direct_native_tables"] == 2 and hint["drawing_title"] == "FLOOR PLANS"
    health = _run_cli("audit", drawing, "--layout", "Model", "--json")["health"]
    codes = {row["code"] for row in health["findings"]}
    assert paper["design_notes_count"] > 0
    # The title INSERT includes the sheet border. Its full extent must not
    # hide independent MTEXT inside the border.
    sheet = _run_cli("inspect", drawing, "--layout", paper["name"], "--json")["inspect"]
    notes = next(n for n in sheet["design_notes"] if n["header"] == "GENERAL NOTES:")
    assert notes["line_count"] == 9
    x0, y0, x1, y1 = sheet["title_block"]["bbox"]
    nx, ny = notes["bbox"][:2]
    assert x0 < nx < x1 and y0 < ny < y1
    assert not codes.intersection({"MISSING_XREFS", "MISSING_TITLE_BLOCK", "MISSING_DESIGN_NOTES"})
    assert "ZERO_LENGTH_ENTITIES" in codes
    assert health["paper_title_block_layouts"] == ["ISO A1"]
    assert not health["has_title_block"] and health["table_count"] == 0

    request = {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
               "params": {"name": "cad_inspect", "arguments": {
                   "file": drawing, "layout": "Model", "fields": "paper_layouts_summary,other_layouts"}}}
    out = subprocess.check_output([str(RUST_BIN), "mcp"], text=True, input=json.dumps(request) + "\n", timeout=60)
    result = json.loads(json.loads(out)["result"]["content"][0]["text"])
    assert result["paper_layouts_summary"] == [paper]
    assert result["other_layouts"] == [hint]


def test_each_layout_extracted_once(tmp_path, monkeypatch):
    drawing = str(PUBLIC_DIR / "sample_AC1018.dwg")
    for transport in ("cli", "mcp"):
        trace = tmp_path / transport
        monkeypatch.setenv("CADPEEK_TRACE_JSONL", str(trace))
        if transport == "cli":
            report = _run_cli("inspect", drawing, "--layout", "all", "--json")["inspect"]
        else:
            request = {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                       "params": {"name": "cad_inspect", "arguments": {"file": drawing, "layout": "all"}}}
            out = subprocess.check_output([str(RUST_BIN), "mcp"], text=True,
                                          input=json.dumps(request) + "\n", timeout=60)
            report = json.loads(json.loads(out)["result"]["content"][0]["text"])
        calls = sum(json.loads(line)["node"] == "inspect.extract"
                    for line in trace.read_text(encoding="utf-8").splitlines())
        assert calls == report["layout_count"] == 4
