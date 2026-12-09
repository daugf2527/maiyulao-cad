# -*- coding: utf-8 -*-
"""End-to-end integration tests for Phase 3 (audit) and Phase 4 (diff/stats) wiring."""

from __future__ import annotations

import base64
import csv
import json
import os
import subprocess
import sys
from pathlib import Path

import pytest

anyio = pytest.importorskip("anyio")
ezdxf = pytest.importorskip("ezdxf")
from ezdxf.math import Vec2
from ezdxf.render import mleader
pytest.importorskip("fastapi")
pytest.importorskip("httpx")
pytest.importorskip("mcp")
from fastapi.testclient import TestClient
pymupdf = pytest.importorskip("pymupdf")


def _build_audit_dxf(path: Path) -> Path:
    doc = ezdxf.new("R2010")
    doc.layers.add("EQUIP")
    doc.layers.add("WALL")
    msp = doc.modelspace()

    # Target circle for MULTILEADER
    msp.add_circle((100, 100), radius=10.0, dxfattribs={"layer": "EQUIP"})

    # MULTILEADER pointing to circle rim (110, 100) with GBK \M+5 text
    ml = msp.add_multileader_mtext("Standard")
    ml.set_content(r"1#\M+5B1AC\M+5C6C6")
    ml.add_leader_line(mleader.ConnectionSide.left, [Vec2(110, 100), Vec2(145, 130)])
    ml.build(insert=Vec2(150, 130))

    # 3 normal 1:1 linear dims + 1 tampered override dim
    for idx in range(3):
        d = msp.add_linear_dim(base=(0, 20 + idx * 8), p1=(0, 0), p2=(50.0, 0))
        d.render()
    d_bad = msp.add_linear_dim(base=(0, 50), p1=(0, 0), p2=(50.0, 0), text="95.0")
    d_bad.render()

    # Gap-stitched 100x50 room polygon (0.3-unit gaps at corners) + mismatched m2 text
    msp.add_line((200, 100), (300, 100), dxfattribs={"layer": "WALL"})
    msp.add_line((300.3, 100), (300, 150), dxfattribs={"layer": "WALL"})
    msp.add_line((300, 150.3), (200, 150), dxfattribs={"layer": "WALL"})
    msp.add_line((200, 150), (200, 100.3), dxfattribs={"layer": "WALL"})
    msp.add_text("水泵房 6500.0 m²", dxfattribs={"insert": (220, 125), "height": 5.0, "layer": "WALL"})

    doc.saveas(path)
    return path


def _build_stats_dxf(path: Path) -> Path:
    doc = ezdxf.new("R2010")
    doc.layers.add("ZONE_NEG", color=1)
    doc.layers.add("ZONE_POS", color=3)
    msp = doc.modelspace()

    # Negative-coordinate 30x20 rectangle (area=600, length=100)
    msp.add_lwpolyline([(-40, -30), (-10, -30), (-10, -10), (-40, -10)], close=True, dxfattribs={"layer": "ZONE_NEG"})
    # Positive-coordinate 50x50 rectangle (area=2500, length=200)
    msp.add_lwpolyline([(200, 200), (250, 200), (250, 250), (200, 250)], close=True, dxfattribs={"layer": "ZONE_POS"})

    blk = doc.blocks.new("VALVE_SYM")
    blk.add_circle((0, 0), 4.0)
    blk.add_attdef("TAG", insert=(0, 0), dxfattribs={"height": 2.0})
    ins = msp.add_blockref("VALVE_SYM", (225, 225), dxfattribs={"layer": "ZONE_POS"})
    ins.add_auto_attribs({"TAG": "V-01"})

    doc.saveas(path)
    return path


def _build_grid_table(msp, x0: float, y0: float, rows: list[list[str]], layer: str = "TBL") -> None:
    col_w, row_h = 50.0, 20.0
    n_rows, n_cols = len(rows), len(rows[0])
    for r in range(n_rows + 1):
        y = y0 - r * row_h
        msp.add_line((x0, y), (x0 + n_cols * col_w, y), dxfattribs={"layer": layer})
    for c in range(n_cols + 1):
        x = x0 + c * col_w
        msp.add_line((x, y0), (x, y0 - n_rows * row_h), dxfattribs={"layer": layer})
    for r_idx, row in enumerate(rows):
        for c_idx, val in enumerate(row):
            msp.add_text(
                val,
                dxfattribs={"insert": (x0 + c_idx * col_w + 5.0, y0 - r_idx * row_h - 12.0), "height": 4.0, "layer": layer},
            )


def _build_diff_pair(dir_path: Path) -> tuple[Path, Path]:
    p_old = dir_path / "rev_old.dxf"
    p_new = dir_path / "rev_new.dxf"

    for p, qty_val, line_y, add_extra in (
        (p_old, "10", 40.0, False),
        (p_new, "25", 46.0, True),
    ):
        doc = ezdxf.new("R2010")
        doc.layers.add("FRAME")
        doc.layers.add("STEEL")
        doc.layers.add("TBL")
        msp = doc.modelspace()
        msp.add_lwpolyline([(0, 0), (320, 0), (320, 220), (0, 220)], close=True, dxfattribs={"layer": "FRAME"})
        _build_grid_table(msp, 20.0, 190.0, [["ITEM", "QTY"], ["A1", qty_val]], layer="TBL")
        msp.add_line((20, line_y), (100, line_y), dxfattribs={"layer": "STEEL"})

        blk = doc.blocks.new("VALVE")
        blk.add_circle((0, 0), 5.0)
        msp.add_blockref("VALVE", (180, 60), dxfattribs={"layer": "STEEL"})
        if add_extra:
            msp.add_blockref("VALVE", (240, 60), dxfattribs={"layer": "STEEL"})
            pblk = doc.blocks.new("PUMP")
            pblk.add_circle((0, 0), 7.0)
            msp.add_blockref("PUMP", (270, 120), dxfattribs={"layer": "STEEL"})
        doc.saveas(p)

    return p_old, p_new


def test_audit_drawing_preserves_exploded_multileader_dim_tamper_and_loop_mismatch(tmp_path: Path):
    import cadpeek
    from cadpeek import audit_drawing

    assert hasattr(cadpeek, "audit_drawing")
    dxf_path = _build_audit_dxf(tmp_path / "audit_e2e.dxf")
    res = audit_drawing(dxf_path, cache_dir=tmp_path / "cache")

    assert res["source"] == str(dxf_path.resolve())
    assert res["layout"] == "Model"

    # Exploded MULTILEADER must still bind to the CIRCLE in semantic_graph
    bindings = res["semantic_graph"]["leader_bindings"]
    assert len(bindings) >= 1
    assert any(
        b["type"] == "MULTILEADER" and b["target_type"] == "CIRCLE" and "1#爆破" in b["text"]
        for b in bindings
    ), f"Unexpected leader bindings: {bindings}"

    # Tampered dimension flagged
    dims = res["dimensions"]
    assert dims["suspect_count"] == 1
    assert dims["suspects"][0]["severity"] == "high"
    assert dims["suspects"][0]["shown_val"] == pytest.approx(95.0)

    # Gap-stitched 0.3-unit polygon + m2 mismatch via legacy gap_tol=0.5 engine;
    # Rust path also detects closed loops (circle)
    assert res["closed_loops"]["loop_count"] >= 1
    res_ez = audit_drawing(dxf_path, gap_tol=0.5, engine="ezdxf", cache_dir=tmp_path / "cache")
    loops = res_ez["closed_loops"]
    assert loops["loop_count"] >= 1
    assert loops["mismatch_count"] >= 1


def test_stats_drawing_csv_and_cli_negative_bbox(tmp_path: Path):
    from cadpeek import stats_drawing

    dxf_path = _build_stats_dxf(tmp_path / "stats_e2e.dxf")
    csv_dir = tmp_path / "csv_out"
    res = stats_drawing(dxf_path, csv_dir=csv_dir, csv_prefix="e2e", cache_dir=tmp_path / "cache")

    assert res["summary"]["total_inserts"] == 1
    assert res["csv_files"] is not None
    blocks_csv = Path(res["csv_files"]["blocks_csv"])
    layers_csv = Path(res["csv_files"]["layers_csv"])
    assert blocks_csv.is_file() and layers_csv.is_file()
    with open(blocks_csv, "r", encoding="utf-8-sig", newline="") as f:
        rows = list(csv.DictReader(f))
    assert any(r["block"] == "VALVE_SYM" and int(r["count"]) == 1 for r in rows)

    env = {**os.environ, "CADPEEK_CACHE_DIR": str(tmp_path / "cli_cache")}
    proc = subprocess.run(
        [sys.executable, "-m", "cadpeek.cli", "stats", str(dxf_path), "--bbox", "-50,-40,0,0", "--json"],
        capture_output=True,
        text=True,
        env=env,
        check=True,
    )
    cli_json = json.loads(proc.stdout)
    by_layer = {row["layer"]: row for row in cli_json["by_layer"]}
    assert set(by_layer.keys()) == {"ZONE_NEG"}
    assert by_layer["ZONE_NEG"]["closed_area"] == pytest.approx(600.0, rel=1e-2)
    assert by_layer["ZONE_NEG"]["total_length"] == pytest.approx(100.0, rel=1e-2)


def test_diff_drawings_identical_multileader_zero_noise_and_revised_redline(tmp_path: Path):
    from cadpeek import diff_drawings

    ml_dxf_a = _build_audit_dxf(tmp_path / "ml_same_a.dxf")
    # Build identical drawing with shifted handles via an ignored layer entity
    doc_b = ezdxf.readfile(ml_dxf_a)
    doc_b.layers.add("IGN_SHIFT")
    # Put extra entity on IGN_SHIFT to validate ignore_layers + zero false noise
    doc_b.modelspace().add_point((999, 999), dxfattribs={"layer": "IGN_SHIFT"})
    ml_dxf_b = tmp_path / "ml_same_b.dxf"
    doc_b.saveas(ml_dxf_b)

    same_res = diff_drawings(ml_dxf_a, ml_dxf_a, cache_dir=tmp_path / "cache")
    assert same_res["counts"]["added"] == 0
    assert same_res["counts"]["removed"] == 0
    assert same_res["counts"]["modified"] == 0

    shifted_res = diff_drawings(ml_dxf_a, ml_dxf_b, ignore_layers={"IGN_SHIFT"}, cache_dir=tmp_path / "cache")
    assert shifted_res["counts"]["added"] == 0
    assert shifted_res["counts"]["removed"] == 0
    assert shifted_res["counts"]["modified"] == 0

    p_old, p_new = _build_diff_pair(tmp_path)
    out_pdf = tmp_path / "redline.pdf"
    out_jpg = tmp_path / "redline.jpg"
    rev_res = diff_drawings(p_old, p_new, out_pdf=out_pdf, out_jpg=out_jpg, cache_dir=tmp_path / "cache")

    assert rev_res["counts"]["added"] >= 1
    assert len(rev_res["table_diffs"]["modified_tables"]) >= 1
    assert rev_res["block_deltas"]["counts"]["VALVE"]["delta"] == 1
    assert rev_res["block_deltas"]["counts"]["PUMP"]["delta"] == 1
    assert len(rev_res["change_clusters"]) >= 1

    assert out_pdf.is_file() and out_pdf.stat().st_size > 1000
    assert out_jpg.is_file() and out_jpg.stat().st_size > 2048
    with pymupdf.open(str(out_pdf)) as pdf_doc:
        assert len(pdf_doc) >= 1

    # Legacy ezdxf/pymupdf redline PDF preserves DIFF_REVCLOUD OCG optional-content layer
    out_pdf_ez = tmp_path / "redline_ez.pdf"
    diff_drawings(p_old, p_new, out_pdf=out_pdf_ez, engine="ezdxf", cache_dir=tmp_path / "cache_ez")
    with pymupdf.open(str(out_pdf_ez)) as pdf_ez:
        ocg_names = {info["name"].upper() for info in pdf_ez.get_ocgs().values()}
    assert "DIFF_REVCLOUD" in ocg_names


def test_cli_audit_stats_diff_subprocesses(tmp_path: Path):
    audit_dxf = _build_audit_dxf(tmp_path / "cli_audit.dxf")
    stats_dxf = _build_stats_dxf(tmp_path / "cli_stats.dxf")
    p_old, p_new = _build_diff_pair(tmp_path)
    out_pdf = tmp_path / "cli_diff.pdf"
    out_jpg = tmp_path / "cli_diff.jpg"
    env = {**os.environ, "CADPEEK_CACHE_DIR": str(tmp_path / "cli_cache2")}

    r_audit = subprocess.run(
        [sys.executable, "-m", "cadpeek.cli", "audit", str(audit_dxf), "--json"],
        capture_output=True, text=True, env=env, check=True,
    )
    assert json.loads(r_audit.stdout)["dimensions"]["suspect_count"] == 1

    r_stats = subprocess.run(
        [sys.executable, "-m", "cadpeek.cli", "stats", str(stats_dxf), "--json"],
        capture_output=True, text=True, env=env, check=True,
    )
    assert json.loads(r_stats.stdout)["summary"]["total_inserts"] == 1

    r_diff = subprocess.run(
        [
            sys.executable, "-m", "cadpeek.cli", "diff", str(p_old), str(p_new),
            "--pdf", str(out_pdf), "--preview", str(out_jpg), "--json",
        ],
        capture_output=True, text=True, env=env, check=True,
    )
    diff_json = json.loads(r_diff.stdout)
    assert diff_json["counts"]["added"] >= 1
    assert out_pdf.is_file() and out_jpg.is_file() and out_jpg.stat().st_size > 2048

    # Human-readable CLI output smoke checks (without --json)
    for cmd_args, expected in (
        (["audit", str(audit_dxf)], "inferred_scale="),
        (["stats", str(stats_dxf)], "[Layer Lengths & Closed Areas]"),
        (["diff", str(p_old), str(p_new)], "[Block Deltas]"),
    ):
        r_human = subprocess.run(
            [sys.executable, "-m", "cadpeek.cli", *cmd_args],
            capture_output=True, text=True, env=env, check=True,
        )
        assert expected in r_human.stdout


def test_mcp_and_fastapi_phase3_4_endpoints(tmp_path: Path, monkeypatch):
    monkeypatch.setenv("CADPEEK_CACHE_DIR", str(tmp_path / "srv_cache"))
    from cadpeek.mcp_server import create_mcp_server
    from cadpeek.server import create_app

    audit_dxf = _build_audit_dxf(tmp_path / "srv_audit.dxf")
    stats_dxf = _build_stats_dxf(tmp_path / "srv_stats.dxf")
    p_old, p_new = _build_diff_pair(tmp_path)
    mcp_jpg = tmp_path / "mcp_diff.jpg"

    srv = create_mcp_server()

    async def _run_mcp():
        tools = {t.name for t in await srv.list_tools()}
        assert {"cad_audit", "cad_stats", "cad_diff"}.issubset(tools)

        au_res = await srv.call_tool("cad_audit", {"file": str(audit_dxf)})
        au_json = json.loads(au_res.content[0].text)
        assert au_json["dimensions"]["suspect_count"] == 1
        assert len(au_json["semantic_graph"]["leader_bindings"]) >= 1

        st_res = await srv.call_tool("cad_stats", {"file": str(stats_dxf)})
        st_json = json.loads(st_res.content[0].text)
        assert st_json["summary"]["total_inserts"] == 1

        df_res = await srv.call_tool(
            "cad_diff",
            {"file_old": str(p_old), "file_new": str(p_new), "out_jpg": str(mcp_jpg)},
        )
        assert len(df_res.content) == 2
        assert df_res.content[0].type == "image"
        df_json = json.loads(df_res.content[1].text)
        assert df_json["counts"]["added"] >= 1
        assert mcp_jpg.is_file() and mcp_jpg.stat().st_size > 2048

    anyio.run(_run_mcp)

    with TestClient(create_app()) as client:
        au_resp = client.post(
            "/v1/audit",
            files={"file": ("srv_audit.dxf", audit_dxf.read_bytes(), "application/octet-stream")},
        )
        assert au_resp.status_code == 200, au_resp.text
        au_json = au_resp.json()
        assert au_json["dimensions"]["suspect_count"] == 1
        assert len(au_json["semantic_graph"]["leader_bindings"]) >= 1

        st_resp = client.post(
            "/v1/stats",
            files={"file": ("srv_stats.dxf", stats_dxf.read_bytes(), "application/octet-stream")},
            data={"region_bbox": "-50,-40,0,0"},
        )
        assert st_resp.status_code == 200, st_resp.text
        st_json = st_resp.json()
        assert [r["layer"] for r in st_json["by_layer"]] == ["ZONE_NEG"]

        df_resp = client.post(
            "/v1/diff",
            files={
                "file_old": ("rev_old.dxf", p_old.read_bytes(), "application/octet-stream"),
                "file_new": ("rev_new.dxf", p_new.read_bytes(), "application/octet-stream"),
            },
        )
        assert df_resp.status_code == 200, df_resp.text
        df_json = df_resp.json()
        assert df_json["counts"]["added"] >= 1
        img_bytes = base64.b64decode(df_json["redline_jpg_base64"])
        assert img_bytes[:2] == b"\xff\xd8" and len(img_bytes) > 2048

        # Local path mode blocked by default, allowed with CADPEEK_ALLOW_LOCAL_PATHS=1
        blocked = client.post("/v1/diff", json={"path_old": str(p_old), "path_new": str(p_new)})
        assert blocked.status_code == 403

        monkeypatch.setenv("CADPEEK_ALLOW_LOCAL_PATHS", "1")
        allowed = client.post("/v1/diff", json={"path_old": str(p_old), "path_new": str(p_new)})
        assert allowed.status_code == 200, allowed.text
        assert allowed.json()["counts"]["added"] >= 1
