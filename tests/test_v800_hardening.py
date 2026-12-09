# -*- coding: utf-8 -*-
"""v8.0.0 Python hardening & regression tests for all 9 audit fixes."""

from __future__ import annotations

import fcntl
import hashlib
import json
import logging
import os
import time
from pathlib import Path
from unittest import mock

import pytest

ezdxf = pytest.importorskip("ezdxf")


def test_decode_cad_text_rejects_surrogates_and_double_backslash_m5():
    from cadpeek.text import decode_cad_text, decode_mtext_preserve_layout

    # UTF-16 surrogates must be left unchanged and remain valid UTF-8
    for sample in (r"\U+D800", r"\u+DFFF", r"A\U+DC00B"):
        out = decode_cad_text(sample)
        assert out == sample
        out.encode("utf-8")
        out_mt = decode_mtext_preserve_layout(sample)
        assert out_mt == sample
        out_mt.encode("utf-8")

    # Valid BMP Unicode escape still decodes
    assert decode_cad_text(r"\U+2162类") == "Ⅲ类"

    # Double-backslash \\M+5xxxx is an escaped literal backslash, NOT GBK hex
    assert decode_cad_text(r"\\M+5B1AC\\M+5C6C6") == r"\\M+5B1AC\\M+5C6C6"
    assert decode_cad_text(r"\\\\M+5B1AC") == r"\\\\M+5B1AC"
    # Odd backslash parity: literal \\ + \M+5B1AC -> \\爆
    assert decode_cad_text(r"\\\M+5B1AC") == r"\\爆"
    assert decode_cad_text(r"\M+5B1AC\M+5C6C6") == "爆破"


def test_entity_aci_preserves_byblock_zero_and_inherits_parent():
    from cadpeek.geometry import entity_aci, get_layer_states

    doc = ezdxf.new("R2010")
    doc.layers.add("PIPES", color=4)
    msp = doc.modelspace()
    e_byblock = msp.add_line((0, 0), (10, 0), dxfattribs={"layer": "PIPES", "color": 0})
    e_bylayer = msp.add_line((0, 0), (10, 0), dxfattribs={"layer": "PIPES", "color": 256})
    e_explicit = msp.add_line((0, 0), (10, 0), dxfattribs={"layer": "PIPES", "color": 1})

    states = get_layer_states(doc)
    assert entity_aci(e_byblock, states) == 0
    assert entity_aci(e_byblock, states, parent_aci=5) == 5
    assert entity_aci(e_byblock, doc, parent_aci=3) == 3
    assert entity_aci(e_bylayer, states) == 4
    assert entity_aci(e_bylayer, doc) == 4
    assert entity_aci(e_explicit, states) == 1


def test_extract_content_linear_time_dedup_5000_texts():
    pytest.importorskip("shapely")
    from cadpeek.core import extract_content
    from cadpeek.geometry import get_layer_states

    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    for i in range(5000):
        x = float((i % 100) * 20)
        y = float((i // 100) * 20)
        msp.add_text(f"T_{i}", dxfattribs={"insert": (x, y), "height": 2.5})
    # Add 50 near-duplicate texts (< 0.5 apart) that must be deduplicated
    for i in range(50):
        x = float((i % 100) * 20) + 0.2
        y = float((i // 100) * 20) + 0.2
        msp.add_text(f"T_{i}", dxfattribs={"insert": (x, y), "height": 2.5})

    states = get_layer_states(doc)
    t0 = time.perf_counter()
    res = extract_content(doc, msp, states)
    elapsed = time.perf_counter() - t0

    assert len(res["texts"]) == 5000
    assert elapsed < 1.5, f"O(N) text dedup took unexpectedly long: {elapsed:.3f}s"


def test_resolve_layout_keeps_small_paperspace_drawing():
    from cadpeek.core import resolve_layout
    from cadpeek.geometry import get_layer_states

    doc = ezdxf.new("R2010")
    ps = doc.layouts.new("SheetA")
    # Only 3 entities (previously dropped by len(best_ps) > 10)
    ps.add_lwpolyline([(0, 0), (297, 0), (297, 210), (0, 210)], close=True)
    ps.add_text("DETAIL", dxfattribs={"insert": (50, 100), "height": 5.0})
    ps.add_circle((150, 105), 25.0)

    states = get_layer_states(doc)
    chosen = resolve_layout(doc, "auto", states)
    assert chosen.name == "SheetA"


def test_file_sha256_returns_full_64_hex_chars(tmp_path: Path):
    from cadpeek.cache_store import file_sha256

    sample = tmp_path / "payload.bin"
    raw = b"cadpeek-v8-hardening-payload"
    sample.write_bytes(raw)

    digest = file_sha256(sample)
    assert len(digest) == 64
    assert digest == hashlib.sha256(raw).hexdigest()


def test_prune_cache_reaps_unlocked_stale_locks_and_keeps_active_locks(tmp_path: Path):
    from cadpeek.cache_store import prune_cache

    stale_lock = tmp_path / "stale.lock"
    active_lock = tmp_path / "active.lock"
    recent_lock = tmp_path / "recent.lock"
    stale_lock.write_text("", encoding="utf-8")
    active_lock.write_text("", encoding="utf-8")
    recent_lock.write_text("", encoding="utf-8")

    now = time.time()
    os.utime(stale_lock, (now - 7200, now - 7200))
    os.utime(active_lock, (now - 7200, now - 7200))
    os.utime(recent_lock, (now - 30, now - 30))

    # Hold exclusive flock on active_lock from an open file descriptor
    with open(active_lock, "r+", encoding="utf-8") as locked_f:
        fcntl.flock(locked_f.fileno(), fcntl.LOCK_EX)
        try:
            removed = prune_cache(tmp_path, max_bytes=10_000_000, lock_max_age_sec=3600.0)
        finally:
            fcntl.flock(locked_f.fileno(), fcntl.LOCK_UN)

    assert not stale_lock.exists()
    assert stale_lock in removed
    assert active_lock.exists()
    assert recent_lock.exists()


def test_pick_rust_font_prefers_cjk_across_dirs_and_theme_warns(
    tmp_path: Path, caplog: pytest.LogCaptureFixture
):
    from cadpeek.rust_bridge import _pick_rust_font, _rust_theme

    d1 = tmp_path / "dir1"
    d2 = tmp_path / "dir2"
    d1.mkdir()
    d2.mkdir()
    # Alphabetically earlier generic .ttc in dir1 must NOT beat CJK font in dir2
    (d1 / "AAA_Generic.ttc").write_bytes(b"fake")
    (d1 / "DejaVuSans.ttf").write_bytes(b"fake")
    cjk_font = d2 / "NotoSansCJK-Regular.ttc"
    cjk_font.write_bytes(b"fake")

    picked = _pick_rust_font([d1, d2])
    assert picked == str(cjk_font)

    # Generic fallback when only generic fonts exist in explicit dirs
    d3 = tmp_path / "dir3"
    d3.mkdir()
    gen = d3 / "Fallback.ttf"
    gen.write_bytes(b"fake")
    assert _pick_rust_font([d3]) == str(gen)

    # Theme mapping + warning on unknown theme
    assert _rust_theme("color") == "light"
    assert _rust_theme("light") == "light"
    assert _rust_theme("dark") == "dark"
    assert _rust_theme("bw") == "bw"
    with caplog.at_level(logging.WARNING, logger="cadpeek.rust_bridge"):
        assert _rust_theme("neon_unknown") == "light"
    assert any("Unknown render theme" in rec.message for rec in caplog.records)


def test_try_rust_inspect_guards_malformed_rows_and_json_errors(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, caplog: pytest.LogCaptureFixture
):
    from cadpeek import rust_bridge

    src = tmp_path / "sample.dxf"
    src.write_text("0\nSECTION\n0\nEOF\n", encoding="utf-8")

    # 1. Malformed short entity_row (< 8 items) and layout missing raw_name must not crash
    payload = {
        "active_layout": "Model",
        "visible_entities": 1,
        "layouts": [{"name": "Layout1", "entities": 25}, "not_a_dict"],
        "entity_rows": [
            ["H_SHORT", "LINE", "0"],  # len < 8 -> safely skipped
            ["H_OK", "LINE", "0", 7, 0.0, 0.0, 10.0, 10.0],
        ],
        "texts": [],
    }

    class _FakeMod:
        @staticmethod
        def inspect_file(*_a, **_kw):
            return json.dumps(payload)

    monkeypatch.setenv("CADPEEK_ENGINE", "auto")
    monkeypatch.setattr(rust_bridge, "_get_rust_mod", lambda: _FakeMod())

    res = rust_bridge.try_rust_inspect(src, sig="a" * 64, cdir=tmp_path / "cache")
    assert res is not None
    parsed, rows, _texts = res
    assert len(rows) == 1
    assert rows[0]["handle"] == "H_OK"
    assert len(parsed["rich_other_layouts"]) == 1

    # 2. Non-dict JSON payload logs warning and returns None cleanly when force=False
    class _BrokenMod:
        @staticmethod
        def inspect_file(*_a, **_kw):
            return json.dumps(["unexpected", "list"])

    monkeypatch.setattr(rust_bridge, "_get_rust_mod", lambda: _BrokenMod())
    with caplog.at_level(logging.WARNING, logger="cadpeek.rust_bridge"):
        res_bad = rust_bridge.try_rust_inspect(src, sig="b" * 64, cdir=tmp_path / "cache")
    assert res_bad is None
    assert any("Failed to unpack Rust inspect payload" in rec.message for rec in caplog.records)
