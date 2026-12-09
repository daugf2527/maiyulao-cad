# -*- coding: utf-8 -*-
"""Regression tests for v8.0.1 quality-report remediation (BUG-05, BUG-07, SEC-01, SEC-03, BUG-08)."""

from __future__ import annotations

import asyncio
import importlib.util
import json
import multiprocessing
import os
import re
import time
import urllib.parse
import zlib
from pathlib import Path
from unittest import mock

import pytest

MINIMAL_DXF = (
    "0\nSECTION\n2\nHEADER\n0\nENDSEC\n"
    "0\nSECTION\n2\nENTITIES\n"
    "0\nLINE\n8\n0\n10\n0.0\n20\n0.0\n11\n100.0\n21\n0.0\n"
    "0\nTEXT\n8\n0\n10\n10.0\n20\n20.0\n40\n5.0\n1\n%%13216@200\n"
    "0\nENDSEC\n0\nEOF\n"
)


def _write_minimal_dxf(path: Path, text: str = "%%13216@200") -> Path:
    body = (
        "0\nSECTION\n2\nHEADER\n0\nENDSEC\n"
        "0\nSECTION\n2\nENTITIES\n"
        "0\nLINE\n8\n0\n10\n0.0\n20\n0.0\n11\n100.0\n21\n0.0\n"
        f"0\nTEXT\n8\n0\n10\n10.0\n20\n20.0\n40\n5.0\n1\n{text}\n"
        "0\nENDSEC\n0\nEOF\n"
    )
    path.write_text(body, encoding="utf-8")
    return path


# ---------------------------------------------------------------------------
# BUG-05: _legacy_fallback_available, probe retention, auto_rotate, missing-extra errors
# ---------------------------------------------------------------------------
def test_bug05_legacy_fallback_available_checks_ezdxf_and_oda(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    from cadpeek import rust_bridge

    dxf = tmp_path / "a.dxf"
    dwg = tmp_path / "b.dwg"

    orig_find_spec = importlib.util.find_spec

    monkeypatch.setattr(importlib.util, "find_spec", lambda name: None if name == "ezdxf" else orig_find_spec(name))
    assert rust_bridge._legacy_fallback_available(dxf) is False
    assert rust_bridge._legacy_fallback_available(dwg) is False

    monkeypatch.setattr(importlib.util, "find_spec", lambda name: object() if name == "ezdxf" else orig_find_spec(name))
    monkeypatch.setattr("cadpeek.config.find_oda_binary", lambda: None)
    assert rust_bridge._legacy_fallback_available(dxf) is True
    assert rust_bridge._legacy_fallback_available(dwg) is False

    monkeypatch.setattr("cadpeek.config.find_oda_binary", lambda: Path("/usr/bin/ODAFileConverter"))
    assert rust_bridge._legacy_fallback_available(dwg) is True


def test_bug05_rust_results_never_discarded_when_legacy_unavailable(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    from cadpeek import rust_bridge

    dxf = _write_minimal_dxf(tmp_path / "tz_like.dxf")
    probe_bad = {
        "tianzheng_suspected": True,
        "unknown_entities": 3,
        "skipped_records": 2,
    }

    class _FakeMod:
        @staticmethod
        def inspect_file(*_a, **_kw):
            return json.dumps({
                "active_layout": "Model",
                "visible_entities": 5,
                "probe": probe_bad,
                "entity_rows": [],
                "texts": [],
            })

        @staticmethod
        def stats_file(*_a, **_kw):
            return json.dumps({
                "active_layout": "Model",
                "total_visible_entities": 5,
                "total_inserts": 1,
                "by_block": [],
                "by_layer": [],
                "probe": probe_bad,
            })

        @staticmethod
        def render_file(_src, out_path, *_a, **_kw):
            Path(out_path).write_bytes(b"\xff\xd8\xff\xe0FAKE_JPEG")
            return json.dumps({
                "ok": True,
                "recommend_fallback": True,
                "fallback_reason": "unsupported_custom_object",
                "probe": probe_bad,
            })

        @staticmethod
        def export_pdf_file(_src, out_path, *_a, **_kw):
            Path(out_path).write_bytes(b"%PDF-1.4\n%%EOF")
            return json.dumps({
                "ok": True,
                "total_pages": 1,
                "recommend_fallback": True,
                "probe": probe_bad,
            })

        @staticmethod
        def audit_file(*_a, **_kw):
            return json.dumps({
                "ok": True,
                "active_layout": "Model",
                "probe": probe_bad,
            })

        @staticmethod
        def frames_file(*_a, **_kw):
            return json.dumps({
                "ok": True,
                "active_layout": "Model",
                "frames": [],
                "probe": probe_bad,
            })

    monkeypatch.setenv("CADPEEK_ENGINE", "auto")
    monkeypatch.setenv("CADPEEK_RENDER_ENGINE", "auto")
    monkeypatch.setattr(rust_bridge, "_get_rust_mod", lambda: _FakeMod())

    # 1. When legacy IS available -> auto mode returns None to allow legacy fallback
    monkeypatch.setattr(rust_bridge, "_legacy_fallback_available", lambda _p: True)
    assert rust_bridge.try_rust_inspect(dxf, sig="a" * 64, cdir=tmp_path / "c1") is None
    assert rust_bridge.try_rust_stats(dxf, engine="auto") is None
    jpg_fb = tmp_path / "fb.jpg"
    assert rust_bridge.try_rust_render(dxf, jpg_fb, engine="auto") is None
    assert not jpg_fb.exists()
    pdf_fb = tmp_path / "fb.pdf"
    assert rust_bridge.try_rust_pdf(dxf, pdf_fb, engine="auto") is None
    assert not pdf_fb.exists()
    assert rust_bridge.try_rust_audit(dxf, engine="auto") is None
    assert rust_bridge.try_rust_frames(dxf, engine="auto") is None

    # 2. When legacy is NOT available -> MUST keep Rust payload + needs_oda_fallback=True!
    monkeypatch.setattr(rust_bridge, "_legacy_fallback_available", lambda _p: False)
    ins = rust_bridge.try_rust_inspect(dxf, sig="b" * 64, cdir=tmp_path / "c2")
    assert ins is not None
    assert ins[0]["engine"] == "rust"
    assert ins[0]["needs_oda_fallback"] is True

    st = rust_bridge.try_rust_stats(dxf, engine="auto")
    assert st is not None and st["engine"] == "rust" and st["needs_oda_fallback"] is True

    jpg_keep = tmp_path / "keep.jpg"
    ren = rust_bridge.try_rust_render(dxf, jpg_keep, engine="auto")
    assert ren is not None and ren["engine"] == "rust" and ren["needs_oda_fallback"] is True
    assert jpg_keep.is_file()

    pdf_keep = tmp_path / "keep.pdf"
    pdf = rust_bridge.try_rust_pdf(dxf, pdf_keep, engine="auto")
    assert pdf is not None and pdf["engine"] == "rust" and pdf["needs_oda_fallback"] is True
    assert pdf_keep.is_file()

    aud = rust_bridge.try_rust_audit(dxf, engine="auto")
    assert aud is not None and aud["engine"] == "rust" and aud["needs_oda_fallback"] is True

    frm = rust_bridge.try_rust_frames(dxf, engine="auto")
    assert frm is not None and frm["engine"] == "rust" and frm["needs_oda_fallback"] is True


def test_bug05_auto_rotate_compat_and_missing_legacy_error(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    from cadpeek import core, rust_bridge

    dxf = _write_minimal_dxf(tmp_path / "compat.dxf")
    calls: dict[str, tuple[tuple, dict]] = {}

    class _NewWheelMod:
        @staticmethod
        def query_file(path, layout="auto", bbox=None, layers=None, types=None, block_name=None, include_points=False, limit=200, auto_rotate=True):
            calls["query"] = ((path, layout), {"auto_rotate": auto_rotate})
            return json.dumps({"ok": True, "entities": []})

        @staticmethod
        def block_instances_file(path, layout="auto", block_filter=None, bbox=None, layer_filter=None, limit=500, auto_rotate=True):
            calls["blocks"] = ((path, layout), {"auto_rotate": auto_rotate})
            return json.dumps({"ok": True, "instances": []})

        @staticmethod
        def loops_file(path, layout="auto", layers=None, bbox=None, min_area=0.0, include_vertices=True, limit=200, auto_rotate=True):
            calls["loops"] = ((path, layout), {"auto_rotate": auto_rotate})
            return json.dumps({"ok": True, "loops": []})

        @staticmethod
        def annotate_review_dxf_json(input_path, out_dxf_path, notes_json="[]", include_audit_anomalies=False, layer_name=None, layout="auto", auto_rotate=True):
            calls["annotate"] = ((input_path, out_dxf_path), {"layout": layout, "auto_rotate": auto_rotate})
            return json.dumps({"ok": True})

    monkeypatch.setattr(rust_bridge, "_get_rust_mod", lambda: _NewWheelMod())
    rust_bridge.try_rust_query(dxf, auto_rotate=False)
    rust_bridge.try_rust_block_instances(dxf, auto_rotate=False)
    rust_bridge.try_rust_loops(dxf, auto_rotate=False)
    rust_bridge.try_rust_annotate(dxf, tmp_path / "out.dxf", layout="Layout1", auto_rotate=False)
    assert calls["query"][1] == {"auto_rotate": False}
    assert calls["blocks"][1] == {"auto_rotate": False}
    assert calls["loops"][1] == {"auto_rotate": False}
    assert calls["annotate"][1] == {"layout": "Layout1", "auto_rotate": False}

    # Missing legacy dependencies must raise clear RuntimeError mentioning maiyulao-cad[legacy]
    orig_find_spec = importlib.util.find_spec
    monkeypatch.setattr(importlib.util, "find_spec", lambda name: None if name in ("ezdxf", "shapely", "networkx") else orig_find_spec(name))
    with pytest.raises(RuntimeError, match=r"maiyulao-cad\[legacy\]"):
        core.audit_drawing(dxf, engine="ezdxf", cache_dir=tmp_path / "c")
    with pytest.raises(RuntimeError, match=r"maiyulao-cad\[legacy\]"):
        core.stats_drawing(dxf, engine="ezdxf", cache_dir=tmp_path / "c")


# ---------------------------------------------------------------------------
# BUG-07: search_cad & CLI search regex=False vs regex=True + error handling
# ---------------------------------------------------------------------------
def test_bug07_search_literal_and_invalid_regex_error(tmp_path: Path):
    from cadpeek.cli import _fast_search_cached, main as cli_main
    from cadpeek.core import inspect_cad, search_cad

    dxf = _write_minimal_dxf(tmp_path / "rebar.dxf", text="%%13216@200")
    cdir = tmp_path / "cache"
    inspect_cad(dxf, no_preview=True, cache_dir=cdir)

    # Literal search hits Φ(Ⅲ) without escaping parens
    lit_hits = search_cad(dxf, "Φ(Ⅲ)", cache_dir=cdir, regex=False)
    assert len(lit_hits["text_hits"]) == 1

    # Fast CLI cache search also supports regex=False
    fast_lit = _fast_search_cached(dxf, "Φ(Ⅲ)", regex=False)
    assert fast_lit is None or len(fast_lit["text_hits"]) == 1

    # Regex search still works with escaped parens
    re_hits = search_cad(dxf, r"Φ\(Ⅲ\)", cache_dir=cdir, regex=True)
    assert len(re_hits["text_hits"]) == 1

    # Invalid regex raises error that is BOTH ValueError and re.error
    with pytest.raises(ValueError, match="Invalid regex pattern") as exc_info:
        search_cad(dxf, "[unclosed", cache_dir=cdir, regex=True)
    assert isinstance(exc_info.value, re.error)

    # CLI search --literal works and invalid regex exits cleanly with code 2
    with mock.patch.dict("os.environ", {"CADPEEK_CACHE_DIR": str(cdir)}):
        cli_main(["search", str(dxf), "Φ(Ⅲ)", "--literal", "--json"])
        with pytest.raises(SystemExit) as sysex:
            cli_main(["search", str(dxf), "[unclosed"])
        assert sysex.value.code == 2


# ---------------------------------------------------------------------------
# SEC-03: CTB zlib decompression bomb guard (16 MB limit)
# ---------------------------------------------------------------------------
def test_sec03_ctb_zlib_bomb_rejected():
    from cadpeek.renderer import _decompress_ctb_text

    # Valid small CTB decompresses fine
    valid_body = b"aci_table{\n 0=\"Color_1\"\n}\nplot_style{\n}\n"
    header = b"PIAFILEVERSION_2.0,CTBVER1,compress\r\npmplotcfg" + b"\x00" * 14
    assert len(header) == 60
    assert _decompress_ctb_text(header + zlib.compress(valid_body)) is not None

    # >16 MB bomb triggers ValueError safety limit
    bomb_payload = zlib.compress(b"A" * (16 * 1024 * 1024 + 4096), level=9)
    with pytest.raises(ValueError, match="exceeds 16 MB safety limit"):
        _decompress_ctb_text(header + bomb_payload)


# ---------------------------------------------------------------------------
# SEC-01 & BUG-08: Server sandbox, CTB 403, workers=1, timeout kill, 413, 400, Content-Disposition
# ---------------------------------------------------------------------------
def test_sec01_and_bug08_fastapi_hardening(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    pytest.importorskip("fastapi")
    pytest.importorskip("httpx")
    from fastapi.testclient import TestClient
    from cadpeek import cli, server

    dxf = _write_minimal_dxf(tmp_path / "srv.dxf", text="HELLO_CAD")
    raw_dxf = dxf.read_bytes()
    monkeypatch.setenv("CADPEEK_CACHE_DIR", str(tmp_path / "srv_cache"))
    monkeypatch.delenv("CADPEEK_ALLOW_LOCAL_PATHS", raising=False)

    # 1. cadpeek-serve --workers 4 must run uvicorn with workers=1 (no N + N^2)
    uv_calls: list[dict] = []
    monkeypatch.setattr("uvicorn.run", lambda *a, **kw: uv_calls.append(kw))
    server.main(["--workers", "4"])
    assert uv_calls[-1]["workers"] == 1
    assert os.environ["CADPEEK_WORKERS"] == "4"
    cli.main(["serve", "--workers", "3"])
    assert uv_calls[-1]["workers"] == 1
    assert os.environ["CADPEEK_WORKERS"] == "3"

    # 2. XREF sandbox forced disabled on uploads and default mode
    xref_target = _write_minimal_dxf(tmp_path / "secret_host.dxf", text="HOST_SECRET_TOKEN")
    dxf_with_xref = tmp_path / "uploader.dxf"
    dxf_with_xref.write_text(
        "0\nSECTION\n2\nTABLES\n0\nTABLE\n2\nBLOCK_RECORD\n0\nENDTAB\n0\nENDSEC\n"
        "0\nSECTION\n2\nBLOCKS\n"
        "0\nBLOCK\n8\n0\n2\nXREF1\n70\n4\n10\n0.0\n20\n0.0\n30\n0.0\n"
        f"1\n{xref_target}\n"
        "0\nENDBLK\n"
        "0\nENDSEC\n"
        "0\nSECTION\n2\nENTITIES\n"
        "0\nTEXT\n8\n0\n10\n10.0\n20\n20.0\n40\n5.0\n1\nMAIN_TEXT\n"
        "0\nENDSEC\n0\nEOF\n",
        encoding="utf-8",
    )

    monkeypatch.setenv("CADPEEK_WORKERS", "2")
    with TestClient(server.create_app()) as client:
        # Uploaded DXF must NOT leak host XREF content
        r_xref = client.post(
            "/v1/inspect",
            files={"file": ("uploader.dxf", dxf_with_xref.read_bytes(), "application/octet-stream")},
            data={"no_preview": "true"},
        )
        assert r_xref.status_code == 200
        assert "HOST_SECRET_TOKEN" not in json.dumps(r_xref.json(), ensure_ascii=False)

        # SEC-01: Local CTB rejected with 403 across all ctb-accepting routes when CADPEEK_ALLOW_LOCAL_PATHS=0
        for ep, extra in (
            ("/v1/inspect", {"no_preview": "true"}),
            ("/v1/crop", {"bbox": "0,0,100,100"}),
            ("/v1/pdf", {}),
            ("/v1/svg", {}),
        ):
            r_ctb = client.post(
                ep,
                files={"file": ("srv.dxf", raw_dxf, "application/octet-stream")},
                data={**extra, "ctb": "/etc/passwd"},
            )
            assert r_ctb.status_code == 403, f"{ep} returned {r_ctb.status_code}: {r_ctb.text}"

        # BUG-08: Parameter coercion errors return 400 (never 500)
        assert client.post(
            "/v1/inspect",
            files={"file": ("srv.dxf", raw_dxf, "application/octet-stream")},
            data={"max_px": "not_an_int"},
        ).status_code == 400
        assert client.post(
            "/v1/audit",
            files={"file": ("srv.dxf", raw_dxf, "application/octet-stream")},
            data={"tol_ratio": "not_a_float"},
        ).status_code == 400
        assert client.post(
            "/v1/annotate",
            files={"file": ("srv.dxf", raw_dxf, "application/octet-stream")},
            data={"notes": "{broken_json"},
        ).status_code == 400
        assert client.post(
            "/v1/crop",
            files={"file": ("srv.dxf", raw_dxf, "application/octet-stream")},
            data={"bbox": "a,b,c,d"},
        ).status_code == 400
        assert client.post(
            "/v1/search",
            files={"file": ("srv.dxf", raw_dxf, "application/octet-stream")},
            data={"pattern": "[unclosed", "regex": "true"},
        ).status_code == 400

        # BUG-08: Streaming upload cap -> 413 Payload Too Large
        monkeypatch.setenv("CADPEEK_MAX_UPLOAD_MB", "0.005")
        big_payload = b"0\nSECTION\n" + b" " * 16384 + b"\n0\nEOF\n"
        r_413 = client.post(
            "/v1/inspect",
            files={"file": ("big.dxf", big_payload, "application/octet-stream")},
        )
        assert r_413.status_code == 413
        monkeypatch.delenv("CADPEEK_MAX_UPLOAD_MB", raising=False)

        # BUG-08: Safe Content-Disposition header (no CR/LF/quote/slash injection + RFC 5987)
        evil_name = 'bad"\r\nX-Injected: 1/测试.dxf'
        r_pdf = client.post(
            "/v1/pdf",
            files={"file": (evil_name, raw_dxf, "application/octet-stream")},
        )
        assert r_pdf.status_code == 200
        cd = r_pdf.headers["content-disposition"]
        assert "\r" not in cd and "\n" not in cd
        assert "filename*=UTF-8''" in cd
        assert urllib.parse.quote("测试.pdf", safe="") in cd


def test_bug08_worker_timeout_kills_process_and_recovers_slot(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    pytest.importorskip("fastapi")
    pytest.importorskip("httpx")
    from fastapi.testclient import TestClient
    from cadpeek import server

    # 1. Direct process termination & reaping test on real spawned child
    ctx = multiprocessing.get_context("spawn")
    res_path = tmp_path / "wres.pkl"
    proc = ctx.Process(
        target=server._spawn_worker_entry,
        args=(time.sleep, (30.0,), str(res_path), "disabled"),
        daemon=True,
    )
    proc.start()
    assert proc.is_alive()
    with pytest.raises(asyncio.TimeoutError):
        asyncio.run(server._await_process_exit(proc, timeout=0.15))
    server._terminate_and_reap(proc)
    assert not proc.is_alive()
    assert proc.exitcode is not None

    # 2. End-to-end TestClient with Semaphore(1): timeout returns 504, kills real child, and next request returns 200
    dxf = _write_minimal_dxf(tmp_path / "slot.dxf", text="SLOT_OK")
    raw_dxf = dxf.read_bytes()
    monkeypatch.setenv("CADPEEK_CACHE_DIR", str(tmp_path / "slot_cache"))
    monkeypatch.setenv("CADPEEK_WORKERS", "1")
    monkeypatch.setenv("CADPEEK_WORKER_TIMEOUT", "5")

    orig_await = server._await_conn_ready
    call_count = 0

    async def _timeout_first(conn_obj, proc_obj, timeout):
        nonlocal call_count
        call_count += 1
        if call_count == 1:
            raise asyncio.TimeoutError()
        return await orig_await(conn_obj, proc_obj, timeout)

    monkeypatch.setattr(server, "_await_conn_ready", _timeout_first)
    with TestClient(server.create_app()) as client:
        r_504 = client.post(
            "/v1/inspect",
            files={"file": ("slot.dxf", raw_dxf, "application/octet-stream")},
            data={"no_preview": "true"},
        )
        assert r_504.status_code == 504

        r_200 = client.post(
            "/v1/inspect",
            files={"file": ("slot.dxf", raw_dxf, "application/octet-stream")},
            data={"no_preview": "true"},
        )
        assert r_200.status_code == 200
        assert r_200.json()["text_count"] >= 1


def test_item4_warm_worker_pool_reuses_pid_kills_timeout_and_isolates_sandbox(monkeypatch: pytest.MonkeyPatch):
    pytest.importorskip("fastapi")
    from cadpeek import server

    monkeypatch.setenv("CADPEEK_ALLOW_LOCAL_PATHS", "1")
    monkeypatch.delenv("CADPEEK_XREF_SANDBOX", raising=False)

    async def _exercise():
        pool = server._WarmWorkerPool(size=1, timeout=5.0)
        try:
            # (a) Consecutive calls reuse the exact same warm worker PID
            pid1 = await pool.run(os.getpid)
            pid2 = await pool.run(os.getpid)
            assert pid1 == pid2
            assert pool.active_pids() == [pid1]

            # XREF sandbox override is applied per-request and restored after completion
            sb_upload = await pool.run(os.getenv, "CADPEEK_XREF_SANDBOX", xref_sandbox="disabled")
            sb_local = await pool.run(os.getenv, "CADPEEK_XREF_SANDBOX", xref_sandbox=None)
            assert sb_upload == "disabled"
            assert sb_local is None
            assert await pool.run(os.getpid) == pid1

            # (b) Hung task times out, kills & reaps the stuck PID, and next request succeeds on a new PID
            with pytest.raises(asyncio.TimeoutError):
                await pool.run(time.sleep, 30.0, timeout=0.2)

            assert pool.active_pids() == []
            with pytest.raises(ProcessLookupError):
                os.kill(pid1, 0)

            t0 = time.perf_counter()
            pid3 = await pool.run(os.getpid, timeout=5.0)
            elapsed = time.perf_counter() - t0
            assert pid3 != pid1
            assert elapsed < 2.0
            assert await pool.run(os.getpid, timeout=5.0) == pid3
        finally:
            pool.shutdown()

    asyncio.run(_exercise())


def test_item3b_mcp_tools_forward_auto_rotate_and_layout(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    anyio = pytest.importorskip("anyio")
    pytest.importorskip("mcp")
    from cadpeek import mcp_server

    dxf = _write_minimal_dxf(tmp_path / "mcp_sig.dxf")
    recorded: dict[str, dict] = {}

    def _spy(name: str, ret: dict):
        def _fn(*args, **kwargs):
            recorded[name] = {"args": args, "kwargs": kwargs}
            return ret
        return _fn

    monkeypatch.setattr(mcp_server, "query_entities", _spy("query", {"ok": True, "entities": []}))
    monkeypatch.setattr(mcp_server, "list_block_instances", _spy("blocks", {"ok": True, "instances": []}))
    monkeypatch.setattr(mcp_server, "extract_loops", _spy("loops", {"ok": True, "loops": []}))
    monkeypatch.setattr(mcp_server, "annotate_drawing", _spy("annotate", {"ok": True, "out": str(tmp_path / "a.dxf")}))

    srv = mcp_server.create_mcp_server()

    async def _run():
        await srv.call_tool("cad_query", {"file": str(dxf), "layout": "L1", "auto_rotate": False})
        await srv.call_tool("cad_block_instances", {"file": str(dxf), "layout": "L2", "auto_rotate": False})
        await srv.call_tool("cad_loops", {"file": str(dxf), "layout": "L3", "auto_rotate": False})
        await srv.call_tool(
            "cad_annotate",
            {"file": str(dxf), "out": str(tmp_path / "out.dxf"), "layout": "L4", "auto_rotate": False},
        )

    anyio.run(_run)
    assert recorded["query"]["kwargs"]["layout"] == "L1"
    assert recorded["query"]["kwargs"]["auto_rotate"] is False
    assert recorded["blocks"]["kwargs"]["layout"] == "L2"
    assert recorded["blocks"]["kwargs"]["auto_rotate"] is False
    assert recorded["loops"]["kwargs"]["layout"] == "L3"
    assert recorded["loops"]["kwargs"]["auto_rotate"] is False
    assert recorded["annotate"]["kwargs"]["layout"] == "L4"
    assert recorded["annotate"]["kwargs"]["auto_rotate"] is False
