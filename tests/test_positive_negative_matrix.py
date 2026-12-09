# -*- coding: utf-8 -*-
"""Systematic Positive vs Negative / Adversarial test matrix for cadpeek v4.0.0."""

from __future__ import annotations

import http.server
import re
import socketserver
import subprocess
import sys
import threading
from pathlib import Path
from unittest import mock

import pytest

ezdxf = pytest.importorskip("ezdxf")

from cadpeek import (
    audit_drawing,
    clear_doc_cache,
    crop_cad,
    decode_cad_text,
    diff_drawings,
    inspect_cad,
    search_cad,
    stats_drawing,
)
from cadpeek.cache_store import ensure_dxf
from cadpeek.geometry import compute_block_local_bboxes, entity_bbox_2d, get_layer_states
from cadpeek.xrefs import convert_tianzheng_via_bridge, probe_dwg_header


def _save_valid_dxf(path: Path) -> Path:
    doc = ezdxf.new("R2010")
    doc.layers.add("MAIN", color=3)
    doc.layers.add("NOTES", color=2)
    msp = doc.modelspace()
    msp.add_lwpolyline([(-200, -100), (200, -100), (200, 100), (-200, 100)], close=True, dxfattribs={"layer": "MAIN"})
    msp.add_text("正常测试中文 %%c16", dxfattribs={"height": 8.0, "insert": (-50, 0), "layer": "MAIN"})
    msp.add_text("辅助标注", dxfattribs={"height": 6.0, "insert": (50, 20), "layer": "NOTES"})
    doc.saveas(str(path))
    return path


# ---------------------------------------------------------------------------
# 1. File / Format / Corruption Negative Cases vs Positive Baseline
# ---------------------------------------------------------------------------
def test_file_and_format_positive_negative(tmp_path: Path):
    cdir = tmp_path / "cache"

    # Negative 1: non-existent file
    with pytest.raises(FileNotFoundError):
        inspect_cad(tmp_path / "missing.dwg", cache_dir=cdir)

    # Negative 2: 0-byte .dwg and 0-byte .dxf
    empty_dwg = tmp_path / "empty.dwg"
    empty_dwg.write_bytes(b"")
    with pytest.raises(ValueError, match="0-byte|Empty"):
        inspect_cad(empty_dwg, cache_dir=cdir)

    empty_dxf = tmp_path / "empty.dxf"
    empty_dxf.write_bytes(b"")
    with pytest.raises(ValueError, match="0-byte|Empty"):
        inspect_cad(empty_dxf, cache_dir=cdir)

    # Negative 3: unsupported extension
    txt_file = tmp_path / "readme.txt"
    txt_file.write_text("hello", encoding="utf-8")
    with pytest.raises(ValueError, match="Unsupported file extension"):
        ensure_dxf(txt_file, cache_dir=cdir)

    # Negative 4: plaintext masquerading as .dwg -> probe sees no AC10 version, ensure_dxf fails cleanly
    fake_dwg = tmp_path / "fake.dwg"
    fake_dwg.write_bytes(b"NOT_A_DWG_FILE_JUST_RANDOM_TEXT" * 10)
    p_fake = probe_dwg_header(fake_dwg)
    assert p_fake["version_code"] is None
    with pytest.raises(RuntimeError):
        ensure_dxf(fake_dwg, cache_dir=cdir)
    # Must NOT leave any corrupted .dxf behind in cache!
    assert list(cdir.glob("*.dxf")) == []

    # Negative 5: truncated/corrupted binary .dwg with valid AC1032 magic -> clean failure, no poison cache
    corrupt_dwg = tmp_path / "corrupt.dwg"
    corrupt_dwg.write_bytes(b"AC1032" + b"\xde\xad\xbe\xef" * 128)
    assert probe_dwg_header(corrupt_dwg)["version_code"] == "AC1032"
    with pytest.raises(RuntimeError):
        ensure_dxf(corrupt_dwg, cache_dir=cdir)
    assert list(cdir.glob("*.dxf")) == []

    # Negative 6: corrupted .dxf -> clean parse error, no orphan SQLite db
    bad_dxf = tmp_path / "corrupt.dxf"
    bad_dxf.write_text("0\nSECTION\n2\nBROKEN_GARBAGE\n", encoding="utf-8")
    with pytest.raises(Exception):
        inspect_cad(bad_dxf, cache_dir=cdir)
    assert list(cdir.glob("*.sqlite")) == []

    # Positive baseline: valid DXF still works cleanly in the exact same cache dir
    ok_dxf = _save_valid_dxf(tmp_path / "valid.dxf")
    info = inspect_cad(ok_dxf, no_preview=True, cache_dir=cdir)
    assert info["text_count"] == 2
    assert info["geometry"]["visible_entities"] == 3


# ---------------------------------------------------------------------------
# 2. Empty / All-Frozen Layers, Bad Layout, Bad/Inverted/Negative BBox
# ---------------------------------------------------------------------------
def test_layers_layouts_and_bbox_positive_negative(tmp_path: Path):
    cdir = tmp_path / "cache"

    # Negative: drawing where ALL layers are frozen/off -> visible_entities==0, bbox==None, no crash
    frozen_dxf = tmp_path / "all_frozen.dxf"
    doc = ezdxf.new("R2010")
    ly = doc.layers.add("HIDDEN")
    ly.freeze()
    ly.off()
    doc.modelspace().add_line((0, 0), (100, 100), dxfattribs={"layer": "HIDDEN"})
    doc.saveas(str(frozen_dxf))

    info_empty = inspect_cad(frozen_dxf, no_preview=True, cache_dir=cdir)
    assert info_empty["geometry"]["visible_entities"] == 0
    assert info_empty["geometry"]["bbox"] is None
    # Cropping empty drawing via norm_bbox raises clean ValueError
    with pytest.raises(ValueError, match="empty bounding box"):
        crop_cad(frozen_dxf, norm_bbox=(0, 0, 500, 500), out=tmp_path / "empty_crop.jpg", cache_dir=cdir)

    # Valid drawing with negative coordinates
    valid_dxf = _save_valid_dxf(tmp_path / "neg_coords.dxf")

    # Negative: non-existent layout name -> ValueError listing available layouts
    with pytest.raises(ValueError, match="not found"):
        inspect_cad(valid_dxf, layout="NoSuchLayout99", no_preview=True, cache_dir=cdir)

    # Negative: crop with neither bbox nor norm_bbox, or wrong tuple length
    with pytest.raises(ValueError, match="Either bbox or norm_bbox"):
        crop_cad(valid_dxf, out=tmp_path / "bad.jpg", cache_dir=cdir)
    with pytest.raises(ValueError, match="4 numbers"):
        crop_cad(valid_dxf, bbox=(0, 0, 100), out=tmp_path / "bad3.jpg", cache_dir=cdir)
    with pytest.raises(ValueError, match="4 numbers"):
        crop_cad(valid_dxf, norm_bbox=(0, 0, 500), out=tmp_path / "badn.jpg", cache_dir=cdir)

    # Positive: inverted & negative world bbox (xmax < xmin, ymax < ymin) auto-normalizes cleanly
    crop_out = crop_cad(valid_dxf, bbox=(150, 80, -150, -80), out=tmp_path / "inv_neg.jpg", cache_dir=cdir)
    assert crop_out.is_file() and crop_out.stat().st_size > 500


# ---------------------------------------------------------------------------
# 3. Normal XClip vs Inverted XClip (Positive vs Negative)
# ---------------------------------------------------------------------------
def test_xclip_normal_vs_inverted():
    from ezdxf.xclip import XClip

    doc = ezdxf.new("R2010")
    blk = doc.blocks.new("SITE")
    blk.add_lwpolyline([(0, 0), (1000, 0), (1000, 1000), (0, 1000)], close=True)
    msp = doc.modelspace()

    ins_norm = msp.add_blockref("SITE", (0, 0))
    XClip(ins_norm).set_wcs_clipping_path([(10, 10), (110, 10), (110, 110), (10, 110)])

    ins_inv = msp.add_blockref("SITE", (0, 0))
    xc_inv = XClip(ins_inv)
    xc_inv.set_wcs_clipping_path([(10, 10), (110, 10), (110, 110), (10, 110)])
    xc_inv.invert_clipping_path(ignore_acad_compatibility=True)
    assert xc_inv.is_inverted_clip

    ls = get_layer_states(doc)
    bc = compute_block_local_bboxes(doc, layer_states=ls)

    # Positive normal XClip: shrunk to [10..110, 10..110]
    bb_norm = entity_bbox_2d(ins_norm, doc=doc, block_bbox_cache=bc)
    assert bb_norm is not None and bb_norm[2] <= 110.1 and bb_norm[3] <= 110.1

    # Negative inverted XClip (hole punched out, outer 1000x1000 remains): must NOT shrink bbox!
    bb_inv = entity_bbox_2d(ins_inv, doc=doc, block_bbox_cache=bc)
    assert bb_inv is not None and bb_inv[2] >= 999.0 and bb_inv[3] >= 999.0


# ---------------------------------------------------------------------------
# 4. Search, Encoding, Layer Filter & Ignore-Layers Positive vs Negative
# ---------------------------------------------------------------------------
def test_search_encoding_and_layer_filtering_positive_negative(tmp_path: Path):
    cdir = tmp_path / "cache"
    dxf_p = _save_valid_dxf(tmp_path / "search_test.dxf")

    # Positive search
    hit = search_cad(dxf_p, "正常测试", cache_dir=cdir)
    assert len(hit["text_hits"]) == 1
    assert hit["crop_cmd"] is not None and "--bbox=" in hit["crop_cmd"]

    # Negative search (0 matches) -> clean empty payload, crop_cmd=None
    miss = search_cad(dxf_p, "ABSOLUTELY_NONEXISTENT_TOKEN_999", cache_dir=cdir)
    assert miss["text_hits"] == []
    assert miss["crop_cmd"] is None

    # Negative malformed regex -> raises re.error cleanly
    with pytest.raises(re.error):
        search_cad(dxf_p, "[unclosed_regex", cache_dir=cdir)

    # Encoding edge cases (MTEXT formatting, %%c/%%d/%%p, \U+ Unicode)
    assert "Ø25" in decode_cad_text("%%c25") or "Φ25" in decode_cad_text("%%c25")
    assert "±0.5" in decode_cad_text("%%p0.5")
    assert "°" in decode_cad_text("90%%d")
    assert "中文" in decode_cad_text(r"{\fSimSun|b1;\H1.5x;\U+4E2D\U+6587}")

    # Stats layer_filter: MAIN only vs non-existent layer
    st_main = stats_drawing(dxf_p, layer_filter="MAIN", cache_dir=cdir)
    assert [ly["layer"] for ly in st_main["by_layer"]] == ["MAIN"]
    st_none = stats_drawing(dxf_p, layer_filter="DOES_NOT_EXIST", cache_dir=cdir)
    assert st_none["by_layer"] == []

    # Diff ignore_layers: change ONLY on NOTES layer -> ignored when ignore_layers={"NOTES"}, caught otherwise
    pytest.importorskip("shapely")
    dxf_v2 = tmp_path / "search_test_v2.dxf"
    doc2 = ezdxf.readfile(str(dxf_p))
    doc2.modelspace().add_line((10, 10), (90, 90), dxfattribs={"layer": "NOTES"})
    doc2.saveas(str(dxf_v2))

    diff_ignored = diff_drawings(dxf_p, dxf_v2, ignore_layers={"NOTES"}, cache_dir=cdir)
    assert diff_ignored["counts"]["added"] == 0

    diff_caught = diff_drawings(dxf_p, dxf_v2, ignore_layers=None, cache_dir=cdir)
    assert diff_caught["counts"]["added"] == 1


# ---------------------------------------------------------------------------
# 5. Audit Tolerance Boundary (3% OK vs 8% medium vs 40% critical override)
# ---------------------------------------------------------------------------
def test_audit_tolerance_boundary_positive_and_negative(tmp_path: Path):
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    # 100.0 actual span -> 103.0 override (3% < 5% tol -> POSITIVE OK!)
    d1 = msp.add_linear_dim(base=(0, -10), p1=(0, 0), p2=(100, 0), text="103", dxfattribs={"layer": "DIM"})
    d1.render()
    # 100.0 actual span -> 140.0 override (40% > 5% tol -> NEGATIVE critical!)
    d2 = msp.add_linear_dim(base=(0, -30), p1=(0, 0), p2=(100, 0), text="140", dxfattribs={"layer": "DIM"})
    d2.render()
    p = tmp_path / "tol_edge.dxf"
    doc.saveas(str(p))

    res = audit_drawing(p, tol_ratio=0.05, cache_dir=tmp_path / "cache")
    anoms = res["dimensions"]["suspects"]
    assert len(anoms) == 1
    assert "140" in str(anoms[0]["shown"])
    assert anoms[0]["severity"] == "high"


# ---------------------------------------------------------------------------
# 6. t3-conv Bridge Returning Bad HTML (502/garbage) -> Must Reject Cleanly
# ---------------------------------------------------------------------------
def test_t3_conv_bridge_rejects_non_dwg_html_response(tmp_path: Path):
    class _BadHandler(http.server.BaseHTTPRequestHandler):
        def do_POST(self):
            n = int(self.headers.get("Content-Length", "0"))
            _ = self.rfile.read(n)
            body = b"<html><body>502 Bad Gateway</body></html>"
            self.send_response(200)
            self.send_header("Content-Length", str(len(body)))
            self.end_headers()
            self.wfile.write(body)

        def log_message(self, format, *args):
            return

    server = socketserver.TCPServer(("127.0.0.1", 0), _BadHandler)
    port = server.server_address[1]
    threading.Thread(target=server.serve_forever, daemon=True).start()
    try:
        src = tmp_path / "tz.dwg"
        src.write_bytes(b"AC1027" + b"\x00" * 20 + b"TCH_DOOR" + b"\x00" * 40)
        out = tmp_path / "out.dwg"
        assert convert_tianzheng_via_bridge(src, out, f"http://127.0.0.1:{port}/convert") is None
        assert not out.exists()
    finally:
        server.shutdown()
        server.server_close()


# ---------------------------------------------------------------------------
# 7. CLI & FastAPI Negative Error Handling + Pool Survival After Error
# ---------------------------------------------------------------------------
def test_cli_and_fastapi_negative_resilience(tmp_path: Path):
    # CLI negative: missing file must return non-zero exit code
    proc = subprocess.run(
        [sys.executable, "-m", "cadpeek.cli", "inspect", str(tmp_path / "no_such_file.dwg")],
        capture_output=True, text=True, timeout=30,
    )
    assert proc.returncode != 0

    # FastAPI negative + resilience check
    pytest.importorskip("fastapi")
    pytest.importorskip("httpx")
    from fastapi.testclient import TestClient
    from cadpeek.server import create_app

    valid_dxf = _save_valid_dxf(tmp_path / "api_ok.dxf")
    with mock.patch.dict("os.environ", {"CADPEEK_CACHE_DIR": str(tmp_path / "api_cache")}):
        app = create_app()
        with TestClient(app) as client:
            # Negative 1: unsupported extension .exe
            r1 = client.post("/v1/inspect", files={"file": ("malware.exe", b"MZ\x90\x00", "application/octet-stream")})
            assert r1.status_code in (400, 422)

            # Negative 2: 0-byte .dwg upload
            r2 = client.post("/v1/inspect", files={"file": ("empty.dwg", b"", "application/octet-stream")})
            assert r2.status_code in (400, 422, 500)

            # Negative 3: /v1/crop with neither bbox nor norm_bbox
            r3 = client.post(
                "/v1/crop",
                files={"file": ("ok.dxf", valid_dxf.read_bytes(), "application/octet-stream")},
            )
            assert r3.status_code in (400, 422)

            # Positive survival check: worker pool is STILL healthy and serves 200 OK!
            r_ok = client.post(
                "/v1/inspect?include_preview=false",
                files={"file": ("ok.dxf", valid_dxf.read_bytes(), "application/octet-stream")},
            )
            assert r_ok.status_code == 200
            assert r_ok.json()["text_count"] == 2
