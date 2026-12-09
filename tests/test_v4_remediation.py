# -*- coding: utf-8 -*-
"""Regression & acceptance tests for Neon v4 remediation (all 3 real-DWG bugs + 6 roadmap gaps)."""

from __future__ import annotations

import base64
import http.server
import io
import json
import logging
import socketserver
import threading
from pathlib import Path
from unittest import mock

import pytest

ezdxf = pytest.importorskip("ezdxf")
pytest.importorskip("PIL")
from PIL import Image

from cadpeek import clear_doc_cache, crop_cad, diff_drawings, export_frames, inspect_cad
from cadpeek.audit import audit_cad
from cadpeek.cache_store import ensure_dxf
from cadpeek.cli import main as cli_main
from cadpeek.core import audit_drawing, prepare_doc_and_layout
from cadpeek.geometry import compute_block_local_bboxes, entity_bbox_2d, get_layer_states, silent_virtual_entities
from cadpeek.renderer import (
    brighten_doc_for_dark_paper,
    contrast_ratio_on_black,
    wcag_brighten_rgb,
    world_bbox_to_pdf_rect,
)
from cadpeek.text import explode_multileaders_in_layout
from cadpeek.xrefs import convert_tianzheng_via_bridge


def _make_basic_dxf(path: Path) -> Path:
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_lwpolyline([(0, 0), (100, 0), (100, 60), (0, 60)], close=True, dxfattribs={"color": 5})
    msp.add_line((0, 0), (100, 60), dxfattribs={"true_color": ezdxf.rgb2int((12, 18, 45))})
    msp.add_text("TUNNEL_SEC", dxfattribs={"height": 5.0, "insert": (10, 30), "color": 7})
    doc.saveas(str(path))
    return path


# ---------------------------------------------------------------------------
# 1. Dark-theme WCAG contrast + render
# ---------------------------------------------------------------------------
def test_dark_theme_wcag_brighten_and_render(tmp_path: Path):
    # Pure dark blue (ACI 5 -> #0000ff) and near-black RGB must brighten to contrast >= 3.5 on black
    for rgb in [(0, 0, 255), (0, 0, 128), (10, 10, 10), (30, 0, 80)]:
        bright = wcag_brighten_rgb(rgb, min_contrast=3.5)
        assert contrast_ratio_on_black(bright) >= 3.5

    dxf_path = _make_basic_dxf(tmp_path / "dark_src.dxf")
    doc = ezdxf.readfile(str(dxf_path))
    msp = doc.modelspace()
    # Add a WIPEOUT entity to ensure it is NOT altered
    wp = msp.add_wipeout([(5, 5), (20, 5), (20, 20), (5, 20)])
    orig_wp_tc = getattr(wp.dxf, "true_color", None)

    brighten_doc_for_dark_paper(doc, min_contrast=3.5)

    for e in msp:
        if e.dxftype() == "WIPEOUT":
            assert getattr(e.dxf, "true_color", None) == orig_wp_tc
            continue
        if e.dxftype() in ("LWPOLYLINE", "LINE"):
            rgb = ezdxf.int2rgb(e.dxf.true_color)
            assert contrast_ratio_on_black(rgb) >= 3.5

    # End-to-end dark theme preview render should have black background and visible brightened strokes
    clear_doc_cache()
    out_jpg = tmp_path / "dark_preview.jpg"
    res = inspect_cad(dxf_path, preview=out_jpg, theme="dark", cache_dir=tmp_path / "cache")
    assert Path(res["preview_jpg"]).is_file()
    with Image.open(out_jpg) as im:
        rgb_im = im.convert("RGB")
        # Corner pixel should be dark background
        r, g, b = rgb_im.getpixel((2, 2))
        assert max(r, g, b) < 40
        # Drawing must contain bright ink pixels (not invisible dark-on-dark)
        bright_px = sum(1 for px in rgb_im.get_flattened_data() if max(px) > 100)
        assert bright_px > 50


# ---------------------------------------------------------------------------
# 2. ezdxf.xclip.XClip clipping on INSERT bbox
# ---------------------------------------------------------------------------
def test_xclip_clips_oversized_insert_bbox():
    from ezdxf.xclip import XClip

    doc = ezdxf.new("R2010")
    blk = doc.blocks.new("BIG_BLK")
    # Block extends from (0, 0) to (1000, 1000)
    blk.add_lwpolyline([(0, 0), (1000, 0), (1000, 1000), (0, 1000)], close=True)

    msp = doc.modelspace()
    ins = msp.add_blockref("BIG_BLK", insert=(10, 20))

    ls = get_layer_states(doc)
    blk_cache = compute_block_local_bboxes(doc, layer_states=ls)

    unclipped = entity_bbox_2d(ins, doc=doc, block_bbox_cache=blk_cache)
    assert unclipped is not None
    assert unclipped[2] >= 1000.0 and unclipped[3] >= 1000.0

    # Apply rectangular XClip [50..200, 60..220] in block/WCS coordinates
    xc = XClip(ins)
    xc.set_wcs_clipping_path([(50, 60), (200, 60), (200, 220), (50, 220)])
    assert xc.has_clipping_path and xc.is_clipping_enabled

    clipped = entity_bbox_2d(ins, doc=doc, block_bbox_cache=blk_cache)
    assert clipped is not None
    assert abs(clipped[0] - 50.0) < 1e-3
    assert abs(clipped[1] - 60.0) < 1e-3
    assert abs(clipped[2] - 200.0) < 1e-3
    assert abs(clipped[3] - 220.0) < 1e-3


# ---------------------------------------------------------------------------
# 3. Tianzheng t3-conv HTTP bridge + ensure_dxf wiring
# ---------------------------------------------------------------------------
def test_t3_conv_bridge_and_ensure_dxf_wiring(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    received_bytes: list[bytes] = []
    converted_payload = b"AC1032" + b"\x00" * 64 + b"CLEAN_T3_DWG"

    class _Handler(http.server.BaseHTTPRequestHandler):
        def do_POST(self):
            n = int(self.headers.get("Content-Length", "0"))
            received_bytes.append(self.rfile.read(n))
            self.send_response(200)
            self.send_header("Content-Type", "application/octet-stream")
            self.send_header("Content-Length", str(len(converted_payload)))
            self.end_headers()
            self.wfile.write(converted_payload)

        def log_message(self, format, *args):
            return

    server = socketserver.TCPServer(("127.0.0.1", 0), _Handler)
    port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    try:
        src_dwg = tmp_path / "tz_sample.dwg"
        src_dwg.write_bytes(b"AC1027" + b"\x00" * 20 + b"TCH_WALL_OBJECT" + b"\x00" * 40)
        out_dwg = tmp_path / "tz_converted.dwg"

        res = convert_tianzheng_via_bridge(src_dwg, out_dwg, f"http://127.0.0.1:{port}/convert")
        assert res == out_dwg
        assert out_dwg.read_bytes() == converted_payload
        assert len(received_bytes) == 1 and b"TCH_WALL_OBJECT" in received_bytes[0]

        # Test ensure_dxf calls bridge before ODA when CADPEEK_T3_CONV_URL is set
        monkeypatch.setenv("CADPEEK_T3_CONV_URL", f"http://127.0.0.1:{port}/convert")
        oda_seen_inputs: list[bytes] = []

        def _fake_subprocess_run(cmd, **_kw):
            in_dir = Path(cmd[3])
            out_dir = Path(cmd[4])
            oda_seen_inputs.append((in_dir / "input.dwg").read_bytes())
            doc = ezdxf.new("R2010")
            doc.saveas(str(out_dir / "input.dxf"))
            return mock.Mock(returncode=0, stdout="", stderr="")

        with (
            mock.patch("cadpeek.cache_store.find_oda_binary", return_value=Path("/usr/bin/ODAFileConverter")),
            mock.patch("cadpeek.cache_store.shutil.which", return_value="/usr/bin/xvfb-run"),
            mock.patch("cadpeek.cache_store.subprocess.run", side_effect=_fake_subprocess_run),
        ):
            dxf_out, _sig = ensure_dxf(src_dwg, cache_dir=tmp_path / "cache")
            assert dxf_out.is_file()
            assert len(oda_seen_inputs) == 1
            assert oda_seen_inputs[0] == converted_payload
    finally:
        server.shutdown()
        server.server_close()

    # Unreachable bridge falls back cleanly to None
    assert convert_tianzheng_via_bridge(src_dwg, tmp_path / "fail.dwg", "http://127.0.0.1:1/convert", timeout=1.0) is None


# ---------------------------------------------------------------------------
# 4. diff --dxf (SDK + CLI + FastAPI /v1/diff)
# ---------------------------------------------------------------------------
def test_diff_dxf_export_sdk_cli_and_api(tmp_path: Path):
    pytest.importorskip("shapely")
    old_dxf = tmp_path / "v1.dxf"
    new_dxf = tmp_path / "v2.dxf"

    doc1 = ezdxf.new("R2010")
    msp1 = doc1.modelspace()
    msp1.add_line((0, 0), (100, 0))
    msp1.add_text("R100", dxfattribs={"height": 4.0, "insert": (10, 10)})
    doc1.saveas(str(old_dxf))

    doc2 = ezdxf.new("R2010")
    msp2 = doc2.modelspace()
    msp2.add_line((0, 0), (100, 0))
    msp2.add_line((20, 20), (80, 20))  # added
    msp2.add_text("R120", dxfattribs={"height": 4.0, "insert": (10, 10)})  # modified
    doc2.saveas(str(new_dxf))

    out_dxf = tmp_path / "redline.dxf"
    res = diff_drawings(old_dxf, new_dxf, out_dxf=out_dxf, cache_dir=tmp_path / "cache")
    assert res["redline_dxf"] == str(out_dxf)
    assert out_dxf.is_file() and out_dxf.stat().st_size > 100

    reloaded = ezdxf.readfile(str(out_dxf))
    layers = {ly.dxf.name for ly in reloaded.layers}
    assert {"DIFF_UNCHANGED", "DIFF_ADDED", "DIFF_REMOVED", "DIFF_MODIFIED", "DIFF_REVCLOUD"}.issubset(layers)
    revclouds = [e for e in reloaded.modelspace() if e.dxf.layer == "DIFF_REVCLOUD"]
    assert len(revclouds) >= 1

    # CLI --dxf flag
    cli_dxf = tmp_path / "cli_redline.dxf"
    with mock.patch.dict("os.environ", {"CADPEEK_CACHE_DIR": str(tmp_path / "cache")}):
        cli_main(["diff", str(old_dxf), str(new_dxf), "--dxf", str(cli_dxf), "--json"])
    assert cli_dxf.is_file()

    # FastAPI /v1/diff include_dxf=true
    pytest.importorskip("fastapi")
    pytest.importorskip("httpx")
    from fastapi.testclient import TestClient
    from cadpeek.server import create_app

    with mock.patch.dict("os.environ", {"CADPEEK_CACHE_DIR": str(tmp_path / "api_cache")}):
        app = create_app()
        with TestClient(app) as client:
            resp = client.post(
                "/v1/diff?include_dxf=true&include_jpg=false&include_pdf=false",
                files=[
                    ("file_old", ("v1.dxf", old_dxf.read_bytes(), "application/octet-stream")),
                    ("file_new", ("v2.dxf", new_dxf.read_bytes(), "application/octet-stream")),
                ],
            )
            assert resp.status_code == 200
            body = resp.json()
            assert body.get("redline_dxf_base64")
            raw_dxf = base64.b64decode(body["redline_dxf_base64"])
            assert b"DIFF_REVCLOUD" in raw_dxf


# ---------------------------------------------------------------------------
# 5. export_frames DisplayList reuse (clustered) & fallback (wide-gap) + dark theme
# ---------------------------------------------------------------------------
def test_export_frames_displaylist_clustered_and_sparse(tmp_path: Path):
    # 5a: Clustered 2-frame drawing -> triggers DisplayList single-page pdf_bytes_to_jpg_regions
    dxf_clustered = tmp_path / "clustered_frames.dxf"
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    for idx, x0 in enumerate((0, 320), start=1):
        msp.add_lwpolyline([(x0, 0), (x0 + 297, 0), (x0 + 297, 210), (x0, 210)], close=True)
        msp.add_line((x0 + 20, 20), (x0 + 260, 180), dxfattribs={"color": 5})
        msp.add_text(f"SHEET-{idx}", dxfattribs={"height": 10.0, "insert": (x0 + 40, 140)})
        msp.add_text(f"图号 A-0{idx}", dxfattribs={"height": 8.0, "insert": (x0 + 40, 100)})
        msp.add_text("比例 1:100", dxfattribs={"height": 8.0, "insert": (x0 + 40, 60)})
    doc.saveas(str(dxf_clustered))

    # Pure Rust frame export also succeeds cleanly on clustered frames
    rust_dir = tmp_path / "clustered_rust_jpgs"
    res_rust = export_frames(dxf_clustered, export_dir=rust_dir, theme="dark", cache_dir=tmp_path / "cache_rust")
    assert res_rust.get("engine") == "rust"
    assert len(res_rust["frames"]) == 2
    assert len(res_rust["exported_jpgs"]) == 2
    for jpg in res_rust["exported_jpgs"]:
        assert Path(jpg).is_file() and Path(jpg).stat().st_size > 500

    # Verify world_bbox_to_pdf_rect coordinate mapping sanity
    class _Rect:
        width = 842.0
        height = 595.0

    r = world_bbox_to_pdf_rect((0, 0, 100, 100), (0, 0, 200, 100), _Rect())
    assert r[0] < r[2] <= 842.0 and r[1] < r[3] <= 595.0

    pytest.importorskip("shapely")
    pytest.importorskip("pymupdf")
    out_dir = tmp_path / "clustered_jpgs"
    with mock.patch("cadpeek.core.pdf_bytes_to_jpg_regions", wraps=__import__("cadpeek.renderer", fromlist=["pdf_bytes_to_jpg_regions"]).pdf_bytes_to_jpg_regions) as spy_dl:
        res = export_frames(dxf_clustered, export_dir=out_dir, theme="dark", engine="pymupdf", cache_dir=tmp_path / "cache")
        assert len(res["frames"]) == 2
        assert len(res["exported_jpgs"]) == 2
        assert spy_dl.call_count == 1
        for jpg in res["exported_jpgs"]:
            assert Path(jpg).is_file() and Path(jpg).stat().st_size > 500

    # 5b: Wide-gap sparse 2-frame drawing -> falls back to per-frame replay to preserve crisp resolution
    dxf_sparse = tmp_path / "sparse_frames.dxf"
    doc_s = ezdxf.new("R2010")
    msp_s = doc_s.modelspace()
    for idx, x0 in enumerate((0, 50000), start=1):
        msp_s.add_lwpolyline([(x0, 0), (x0 + 297, 0), (x0 + 297, 210), (x0, 210)], close=True)
        msp_s.add_text(f"FAR-{idx}", dxfattribs={"height": 10.0, "insert": (x0 + 40, 140)})
        msp_s.add_text(f"图号 B-0{idx}", dxfattribs={"height": 8.0, "insert": (x0 + 40, 100)})
        msp_s.add_text("比例 1:200", dxfattribs={"height": 8.0, "insert": (x0 + 40, 60)})
    doc_s.saveas(str(dxf_sparse))

    out_sparse = tmp_path / "sparse_jpgs"
    with mock.patch("cadpeek.core.pdf_bytes_to_jpg_regions") as spy_dl_sparse:
        res_s = export_frames(dxf_sparse, export_dir=out_sparse, engine="pymupdf", cache_dir=tmp_path / "cache")
        assert len(res_s["frames"]) == 2
        assert len(res_s["exported_jpgs"]) == 2
        assert spy_dl_sparse.call_count == 0


# ---------------------------------------------------------------------------
# 6. In-process LRU doc cache + raw/render slot isolation
# ---------------------------------------------------------------------------
def test_in_process_lru_doc_cache_and_slot_isolation(tmp_path: Path):
    clear_doc_cache()
    dxf_path = _make_basic_dxf(tmp_path / "lru_test.dxf")
    cdir = tmp_path / "cache"

    orig_loader = __import__("cadpeek.core", fromlist=["load_decoded_doc"]).load_decoded_doc
    with mock.patch("cadpeek.core.load_decoded_doc", side_effect=orig_loader) as spy_load:
        # 1st crop populates SQLite + render:color: slot (inspect promotes raw -> render or crop loads render)
        crop_cad(dxf_path, bbox=(0, 0, 50, 50), out=tmp_path / "c1.jpg", cache_dir=cdir)
        loads_after_first = spy_load.call_count
        # Simulate ensure_dxf disk-LRU mtime touch; in-process cache must STILL hit via content sig
        import os

        os.utime(dxf_path, None)
        crop_cad(dxf_path, bbox=(50, 0, 100, 60), out=tmp_path / "c2.jpg", cache_dir=cdir)
        crop_cad(dxf_path, bbox=(10, 10, 90, 50), out=tmp_path / "c3.jpg", cache_dir=cdir)
        assert spy_load.call_count == loads_after_first

        # raw slot stays completely isolated from mutated render:color: doc
        prep_raw = prepare_doc_and_layout(dxf_path, cache_dir=cdir, cache_slot="raw")
        prep_ren = prepare_doc_and_layout(dxf_path, cache_dir=cdir, cache_slot="render:color:")
        assert prep_raw.doc is not prep_ren.doc

        # clear_doc_cache forces fresh reload
        clear_doc_cache()
        prepare_doc_and_layout(dxf_path, cache_dir=cdir, cache_slot="raw")
        assert spy_load.call_count > loads_after_first


# ---------------------------------------------------------------------------
# 7. Real-DWG bug fixes: FIELD log silence, POLYLINE mleader hint, table header area check
# ---------------------------------------------------------------------------
def test_silent_virtual_entities_suppresses_ezdxf_warning_logger(caplog: pytest.LogCaptureFixture):
    ez_logger = logging.getLogger("ezdxf")
    orig_level = ez_logger.level

    class _FakeEntity:
        def virtual_entities(self):
            logging.getLogger("ezdxf").warning("copy process ignored FIELD(#B5D8F)")
            print("noisy stdout leak")
            return ["ok"]

    buf = io.StringIO()
    with caplog.at_level(logging.WARNING, logger="ezdxf"):
        with mock.patch("sys.stdout", buf):
            out = silent_virtual_entities(_FakeEntity())
    assert out == ["ok"]
    assert buf.getvalue() == ""
    assert "FIELD(#B5D8F)" not in caplog.text
    assert ez_logger.level == orig_level


def test_polyline_mleader_hint_and_table_column_header_area_check(tmp_path: Path):
    # 7a: Fake MULTILEADER exploding into TEXT + POLYLINE + HATCH arrowhead (like 11.1-1)
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    # Target circle at (0, 0)
    msp.add_circle((0, 0), radius=5.0, dxfattribs={"layer": "STRUCT"})
    # Simulate exploded MULTILEADER hint directly via _cadpeek_mleader_hints + also verify explode_multileaders_in_layout
    fake_doc = ezdxf.new("R2010")
    fmsp = fake_doc.modelspace()
    t_ent = fmsp.add_text("主厂房", dxfattribs={"insert": (50, 30), "height": 3.0})
    p_ent = fmsp.add_polyline2d([(50, 30), (20, 10), (2, 1)])  # POLYLINE (2D), not LWPOLYLINE
    h_ent = fmsp.add_hatch()
    h_ent.paths.add_polyline_path([(0, 0), (3, 1), (3, -1)], is_closed=True)

    # Check _capture_mleader_hint directly via mocked virtual_entities on a stub MULTILEADER
    from cadpeek.text import _capture_mleader_hint

    class _StubML:
        context = None

        class dxf:
            layer = "ANNO"

    hint = _capture_mleader_hint(_StubML(), [t_ent, p_ent, h_ent], "ANNO")
    assert hint is not None
    assert hint["decoded_text"] == "主厂房"
    assert len(hint["paths"]) == 1
    # Tip (index 0) must point toward arrowhead at (2, 1), NOT the text end (50, 30)
    tip = hint["paths"][0][0]
    assert abs(tip[0] - 2.0) < 0.1 and abs(tip[1] - 1.0) < 0.1

    # 7b: Table column-header area inheritance + skipping inside_table loops
    pytest.importorskip("shapely")
    pytest.importorskip("networkx")
    doc_a = ezdxf.new("R2010")
    msp_a = doc_a.modelspace()
    # Real excavation section loop: 10 x 4.7336 = 47.336 m^2 (scale 1:1)
    msp_a.add_lwpolyline([(0, 0), (10, 0), (10, 4.7336), (0, 4.7336)], close=True, dxfattribs={"layer": "EXCAV"})
    # Fake table cell box inside table bbox: 20 x 10 = 200 (must be skipped!)
    msp_a.add_lwpolyline([(100, 0), (120, 0), (120, 10), (100, 10)], close=True, dxfattribs={"layer": "TABLE"})
    ls_a = get_layer_states(doc_a)
    tables = [
        {
            "source": "grid_lines",
            "layer": "TABLE",
            "bbox": [99.0, -1.0, 121.0, 11.0],
            "rows": [
                "围岩类别  |  开挖断面 (㎡)  |  备注",
                "Ⅲ类  |  47.336  |  钻爆",
            ],
        }
    ]
    res = audit_cad(doc_a, msp_a, ls_a, texts=[], dims=[], tables=tables)
    checks = res["closed_loops"]["area_cross_checks"]
    assert len(checks) == 1
    assert checks[0]["claimed_m2"] == pytest.approx(47.336, rel=1e-3)
    assert checks[0]["status"] == "match"
    # Matched loop must be the real 47.336 excavation polygon, NOT the 200.0 table cell box
    assert checks[0]["area_cad"] == pytest.approx(47.336, rel=1e-2)

    # 7c: LEADER with raw tuple vertices (seen in AC1015/AC1018 DWGs) must not crash
    from cadpeek.audit import _extract_leader_paths

    class _TupleLeader:
        vertices = [(0.0, 0.0, 0.0), (15.0, 10.0, 0.0)]

        class dxf:
            extrusion = (0.0, 0.0, 1.0)

        def dxftype(self):
            return "LEADER"

    lpaths = _extract_leader_paths(_TupleLeader(), rot_mat=None)
    assert len(lpaths) == 1
    assert lpaths[0][0] == (0.0, 0.0) and lpaths[0][1] == (15.0, 10.0)


# ---------------------------------------------------------------------------
# 8. Telemetry stage logging (stderr only, pure stdout JSON, JSONL trace file)
# ---------------------------------------------------------------------------
def test_telemetry_verbose_stderr_and_jsonl_trace_never_pollute_stdout(tmp_path: Path):
    import subprocess
    import sys
    from cadpeek import get_trace_events, set_trace_capture

    dxf_p = _make_basic_dxf(tmp_path / "trace_sample.dxf")
    trace_file = tmp_path / "trace.jsonl"
    cdir = tmp_path / "cache"

    # CLI -v + --trace-log + --json: stdout MUST be 100% pure JSON, stderr has stage logs
    env = dict(__import__("os").environ)
    env["CADPEEK_CACHE_DIR"] = str(cdir)
    proc = subprocess.run(
        [sys.executable, "-m", "cadpeek.cli", "-v", "--trace-log", str(trace_file), "inspect", str(dxf_p), "--json"],
        capture_output=True, text=True, env=env, timeout=30,
    )
    assert proc.returncode == 0
    parsed = json.loads(proc.stdout)
    assert parsed["text_count"] == 1
    assert "stage=inspect.pipeline" in proc.stderr
    assert ("stage=doc.prepare" in proc.stderr or "stage=rust.inspect" in proc.stderr)
    assert ("stage=render.layout" in proc.stderr or "stage=rust.render" in proc.stderr)

    # JSONL trace file contains structured records with ms & rss_mb
    lines = [json.loads(ln) for ln in trace_file.read_text(encoding="utf-8").splitlines() if ln.strip()]
    stages = {rec["stage"] for rec in lines}
    assert "inspect.pipeline" in stages
    assert ("rust.inspect" in stages or {"cache.ensure_dxf", "doc.load_decoded", "doc.prepare"}.issubset(stages))
    assert ("render.layout" in stages or "rust.render" in stages)
    assert all(isinstance(rec["ms"], (int, float)) and rec["ok"] is True for rec in lines)

    # In-memory capture API
    clear_doc_cache()
    set_trace_capture(True, clear=True)
    try:
        inspect_cad(dxf_p, no_preview=True, cache_dir=cdir)
        events = get_trace_events(clear=True)
    finally:
        set_trace_capture(False, clear=True)
    assert any(ev["stage"] == "inspect.pipeline" and ev.get("sqlite_cache_hit") is True for ev in events)
