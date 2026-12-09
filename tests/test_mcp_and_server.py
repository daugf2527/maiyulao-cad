# -*- coding: utf-8 -*-
"""Tests for cadpeek MCPServer (mcp_server.py) and FastAPI ProcessPool server (server.py)."""

from __future__ import annotations

import base64
import json
from pathlib import Path

import pytest

anyio = pytest.importorskip("anyio")
ezdxf = pytest.importorskip("ezdxf")
pytest.importorskip("fastapi")
pytest.importorskip("httpx")
pytest.importorskip("mcp")
from fastapi.testclient import TestClient


def _create_sample_dxf(path: Path) -> Path:
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_lwpolyline([(0, 0), (400, 0), (400, 300), (0, 300)], close=True)
    msp.add_text("主厂房平面图", dxfattribs={"insert": (60, 220), "height": 12})

    # 2x2 LINE+TEXT grid table
    for y in (40, 80, 120):
        msp.add_line((200, y), (360, y))
    for x in (200, 280, 360):
        msp.add_line((x, 40), (x, 120))
    msp.add_text("编号", dxfattribs={"insert": (220, 95), "height": 6})
    msp.add_text("名称", dxfattribs={"insert": (300, 95), "height": 6})
    msp.add_text("A1", dxfattribs={"insert": (220, 55), "height": 6})
    msp.add_text("水泵", dxfattribs={"insert": (300, 55), "height": 6})

    doc.saveas(path)
    return path


def test_mcp_server_tools_and_multimodal_outputs(tmp_path: Path, monkeypatch):
    monkeypatch.setenv("CADPEEK_CACHE_DIR", str(tmp_path / "mcp_cache"))
    from cadpeek.mcp_server import create_mcp_server

    dxf_path = _create_sample_dxf(tmp_path / "mcp_sample.dxf")
    srv = create_mcp_server()

    async def _run():
        tools = {t.name for t in await srv.list_tools()}
        assert {"cad_inspect", "cad_search", "cad_crop", "cad_tables", "cad_frames", "cad_doctor"}.issubset(tools)

        ins_res = await srv.call_tool("cad_inspect", {"file": str(dxf_path), "grid": True})
        assert len(ins_res.content) == 2
        assert ins_res.content[0].type == "image"
        ins_json = json.loads(ins_res.content[1].text)
        assert ins_json["norm_coord_convention"] == "0..1 top-left"
        assert "view_bbox" in ins_json

        srch_res = await srv.call_tool("cad_search", {"file": str(dxf_path), "pattern": "主厂房"})
        srch_json = json.loads(srch_res.content[0].text)
        assert len(srch_json["text_hits"]) == 1

        crop_res = await srv.call_tool(
            "cad_crop",
            {"file": str(dxf_path), "norm_bbox": [100, 100, 900, 900], "grid": True},
        )
        assert len(crop_res.content) == 2
        assert crop_res.content[0].type == "image"
        crop_json = json.loads(crop_res.content[1].text)
        assert crop_json["norm_coord_convention"] == "0..1 top-left"
        assert Path(crop_json["crop_path"]).is_file()

        tbl_res = await srv.call_tool("cad_tables", {"file": str(dxf_path)})
        tbl_json = json.loads(tbl_res.content[0].text)
        assert tbl_json["grid_tables"] >= 1
        assert any(t["source"] == "line_grid" for t in tbl_json["tables"])

        frm_res = await srv.call_tool("cad_frames", {"file": str(dxf_path)})
        frm_json = json.loads(frm_res.content[0].text)
        assert "frames" in frm_json and len(frm_json["frames"]) >= 1

        doc_res = await srv.call_tool("cad_doctor", {})
        doc_json = json.loads(doc_res.content[0].text)
        assert "dependencies" in doc_json and "sqlite_rtree" in doc_json

    anyio.run(_run)


def test_fastapi_server_endpoints(tmp_path: Path, monkeypatch):
    monkeypatch.setenv("CADPEEK_CACHE_DIR", str(tmp_path / "srv_cache"))
    from cadpeek.server import create_app

    dxf_path = _create_sample_dxf(tmp_path / "srv_sample.dxf")
    raw_bytes = dxf_path.read_bytes()

    with TestClient(create_app()) as client:
        h = client.get("/health")
        assert h.status_code == 200
        h_json = h.json()
        assert "dependencies" in h_json and "sqlite_rtree" in h_json

        ins = client.post(
            "/v1/inspect",
            files={"file": ("srv_sample.dxf", raw_bytes, "application/octet-stream")},
            data={"no_preview": "true"},
        )
        assert ins.status_code == 200, ins.text
        ins_json = ins.json()
        assert ins_json["text_count"] >= 5

        srch = client.post(
            "/v1/search",
            files={"file": ("srv_sample.dxf", raw_bytes, "application/octet-stream")},
            data={"pattern": "主厂房"},
        )
        assert srch.status_code == 200, srch.text
        assert len(srch.json()["text_hits"]) == 1

        crp = client.post(
            "/v1/crop",
            files={"file": ("srv_sample.dxf", raw_bytes, "application/octet-stream")},
            data={"norm_bbox": "100,100,900,900", "grid": "true"},
        )
        assert crp.status_code == 200, crp.text
        crp_json = crp.json()
        img_bytes = base64.b64decode(crp_json["image_base64"])
        assert img_bytes[:2] == b"\xff\xd8"
        assert crp_json["norm_coord_convention"] == "0..1 top-left"

        pdf_resp = client.post(
            "/v1/pdf",
            files={"file": ("srv_sample.dxf", raw_bytes, "application/octet-stream")},
        )
        assert pdf_resp.status_code == 200, pdf_resp.text
        assert pdf_resp.headers["content-type"].startswith("application/pdf")
        assert pdf_resp.content[:4] == b"%PDF"
