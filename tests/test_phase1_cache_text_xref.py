# -*- coding: utf-8 -*-
"""Phase 1 Foundation tests: config, streaming text/fonts, XREF/dwginfo, cache + RTREE."""

from __future__ import annotations

import os
import shutil
import struct
import threading
import time
from pathlib import Path

import pytest

ezdxf = pytest.importorskip("ezdxf")
from ezdxf import xref as ez_xref


def _make_valid_single_byte_shx() -> bytes:
    header = b"AutoCAD-86 shapes 1.0\r\n"
    body = struct.pack("<BHHHHH", 0x1A, 65, 65, 1, 65, 3) + b"A\x00\x00EOF"
    return header + body


# ---------------------------------------------------------------------------
# 1. Config tests
# ---------------------------------------------------------------------------


def test_config_v4_helpers(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    from cadpeek.config import (
        find_font_dirs,
        get_cache_max_bytes,
        get_t3_conv_url,
        resolve_ctb_path,
    )

    custom_fonts = tmp_path / "my_fonts"
    custom_fonts.mkdir()
    monkeypatch.setenv("CADPEEK_FONT_DIRS", f"{custom_fonts}:{tmp_path / 'missing_dir'}")
    dirs = find_font_dirs()
    assert custom_fonts in dirs
    assert (tmp_path / "missing_dir") not in dirs

    monkeypatch.delenv("CADPEEK_CACHE_MAX_GB", raising=False)
    assert get_cache_max_bytes() == int(10.0 * (1024**3))

    monkeypatch.setenv("CADPEEK_CACHE_MAX_GB", "2.5")
    assert get_cache_max_bytes() == int(2.5 * (1024**3))

    monkeypatch.setenv("CADPEEK_CACHE_MAX_GB", "0")
    assert get_cache_max_bytes() == 0

    monkeypatch.setenv("CADPEEK_CACHE_MAX_GB", "-3")
    assert get_cache_max_bytes() == 0

    monkeypatch.delenv("CADPEEK_T3_CONV_URL", raising=False)
    assert get_t3_conv_url() is None
    monkeypatch.setenv("CADPEEK_T3_CONV_URL", "   ")
    assert get_t3_conv_url() is None
    monkeypatch.setenv("CADPEEK_T3_CONV_URL", " http://127.0.0.1:9001/convert ")
    assert get_t3_conv_url() == "http://127.0.0.1:9001/convert"

    ctb = tmp_path / "monochrome.ctb"
    ctb.write_bytes(b"ctb-data")
    assert resolve_ctb_path(ctb) == ctb.resolve()
    assert resolve_ctb_path(tmp_path / "missing.ctb") is None
    monkeypatch.setenv("CADPEEK_CTB", str(ctb))
    assert resolve_ctb_path() == ctb.resolve()


# ---------------------------------------------------------------------------
# 2. Text & Font tests
# ---------------------------------------------------------------------------


def test_text_exports_and_decoding():
    from cadpeek.text import (
        ACI_NAMES,
        REBAR_CODES,
        aci_label,
        decode_cad_text,
        decode_mtext_preserve_layout,
        group_text_rows,
        stitch_vertical_cjk,
    )

    assert set(REBAR_CODES.keys()) == {"%%130", "%%131", "%%132", "%%133", "%%134"}
    assert 1 in ACI_NAMES
    assert "红" in aci_label(1)
    assert decode_cad_text(r"\M+5B1AC\M+5C6C6") == "爆破"
    assert decode_cad_text(r"\\M+5B1AC\\M+5C6C6") == r"\\M+5B1AC\\M+5C6C6"
    assert decode_cad_text(r"\\\M+5B1AC") == r"\\爆"
    assert decode_cad_text("%%130 %%131 %%132 %%133 %%134") == "Φ(Ⅰ) Φ(Ⅱ) Φ(Ⅲ) Φ(Ⅳ) Φ(R)"
    assert decode_cad_text("%%c50 %%d90 %%p2 %%% %%u下划线%%O") == "Ø50 °90 ±2 % 下划线"
    assert decode_mtext_preserve_layout(r"{\H2.0;\M+5B1AC\P%%13216}") == r"{\H2.0;爆\PΦ(Ⅲ)16}"

    rows = group_text_rows(
        [
            {"x": 20.0, "y": 100.0, "text": "B"},
            {"x": 10.0, "y": 102.0, "text": "A"},
        ],
        y_tol=5.0,
    )
    assert len(rows) == 1 and rows[0]["line"] == "A  |  B"

    stitched = stitch_vertical_cjk(
        [
            {"type": "TEXT", "text": "设", "x": 10.0, "y": 30.0, "height": 5.0, "layer": "0"},
            {"type": "TEXT", "text": "计", "x": 10.0, "y": 20.0, "height": 5.0, "layer": "0"},
            {"type": "TEXT", "text": "图", "x": 10.0, "y": 10.0, "height": 5.0, "layer": "0"},
        ]
    )
    assert len(stitched) == 1 and stitched[0]["text"] == "设计图"


def test_load_decoded_doc_and_explode_multileaders(tmp_path: Path):
    from cadpeek.text import load_decoded_doc

    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_text(r"\M+5B1AC\M+5C6C6 %%13216", dxfattribs={"insert": (0, 0), "height": 5})
    msp.add_mtext(r"{\H2.0;\M+5B1AC %%c50}")
    ml_builder = msp.add_multileader_mtext("Standard")
    ml_builder.set_content(r"\M+5B1AC\M+5C6C6")
    ml_builder.add_leader_line(
        ezdxf.render.mleader.ConnectionSide.left,
        [ezdxf.math.Vec2(0, 0), ezdxf.math.Vec2(5, 5)],
    )
    ml_builder.build(insert=ezdxf.math.Vec2(10, 10))

    dxf_path = tmp_path / "ml_test.dxf"
    doc.saveas(dxf_path)

    loaded = load_decoded_doc(dxf_path)
    msp_loaded = loaded.modelspace()
    assert len(list(msp_loaded.query("MULTILEADER"))) == 0
    all_texts = [e.dxf.text for e in msp_loaded.query("TEXT")] + [
        e.text for e in msp_loaded.query("MTEXT")
    ]
    assert any("爆破 Φ(Ⅲ)16" in t for t in all_texts)
    assert any("爆破" in t for t in all_texts)


def test_convert_dxf_m5_streaming(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    from cadpeek.text import convert_dxf_m5_streaming

    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_text(r"\M+5B1AC\M+5C6C6", dxfattribs={"insert": (0, 0), "height": 5})
    msp.add_mtext(r"\\M+5B1AC\\M+5C6C6")
    src = tmp_path / "raw_m5.dxf"
    dst = tmp_path / "decoded.dxf"
    doc.saveas(src)

    # Ensure it never reads the whole file via Path.read_text / Path.read_bytes
    def _forbid_read_text(self, *args, **kwargs):
        raise AssertionError("convert_dxf_m5_streaming must stream line-by-line, not call read_text")

    monkeypatch.setattr(Path, "read_text", _forbid_read_text)
    convert_dxf_m5_streaming(src, dst)

    assert dst.exists()
    loaded = ezdxf.readfile(str(dst))
    texts = [e.dxf.text for e in loaded.modelspace().query("TEXT")]
    mtexts = [e.text for e in loaded.modelspace().query("MTEXT")]
    assert "爆破" in texts
    assert any(r"\\M+5B1AC\\M+5C6C6" in mt for mt in mtexts)


def test_apply_font_styles_preserves_ttf_single_shx_and_rejects_bigfont(tmp_path: Path):
    from cadpeek.config import primary_cjk_font_name
    from cadpeek.text import apply_font_styles

    font_dir = tmp_path / "fonts"
    font_dir.mkdir()
    # Mock BigFont .shx (ezdxf.fonts.shapefile raises UnsupportedShapeFile on this header)
    (font_dir / "hztxt.shx").write_bytes(b"AutoCAD-86 bigfont 1.0\r\n\x1a\x00\x00")
    # Real minimal single-byte .shx
    (font_dir / "valid_single.shx").write_bytes(_make_valid_single_byte_shx())

    doc = ezdxf.new("R2010")
    doc.styles.add("CJK_TTF", font="NotoSansCJK-Regular.ttc", dxfattribs={"width": 0.75})
    st_big = doc.styles.add("BIGFONT_STYLE", font="hztxt.shx", dxfattribs={"width": 0.8})
    st_big.dxf.bigfont = "hztxt.shx"
    st_miss = doc.styles.add("MISSING_STYLE", font="no_such_font.shx", dxfattribs={"width": 0.65})
    st_miss.dxf.bigfont = "missing_big.shx"
    doc.styles.add("SINGLE_SHX", font="valid_single.shx", dxfattribs={"width": 0.9})

    summary = apply_font_styles(doc, font_dirs=[font_dir])
    cjk_fallback = primary_cjk_font_name()

    assert doc.styles.get("CJK_TTF").dxf.font == "NotoSansCJK-Regular.ttc"
    assert doc.styles.get("CJK_TTF").dxf.width == pytest.approx(0.75)

    assert doc.styles.get("BIGFONT_STYLE").dxf.bigfont == ""
    assert doc.styles.get("BIGFONT_STYLE").dxf.font == cjk_fallback
    assert doc.styles.get("BIGFONT_STYLE").dxf.width == pytest.approx(0.8)

    assert doc.styles.get("MISSING_STYLE").dxf.bigfont == ""
    assert doc.styles.get("MISSING_STYLE").dxf.font == cjk_fallback
    assert doc.styles.get("MISSING_STYLE").dxf.width == pytest.approx(0.65)

    assert doc.styles.get("SINGLE_SHX").dxf.font == "valid_single.shx"
    assert doc.styles.get("SINGLE_SHX").dxf.width == pytest.approx(0.9)
    assert "CJK_TTF" in summary["preserved"]
    assert "SINGLE_SHX" in summary["preserved"]
    assert "BIGFONT_STYLE" in summary["fallback"]


def test_apply_font_styles_bigfont_default_width_becomes_078_and_caches_font_dirs(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch
):
    from cadpeek import text as text_mod
    from cadpeek.text import apply_font_styles

    font_dir = tmp_path / "cached_fonts"
    font_dir.mkdir()
    scan_calls = 0
    orig_scan = text_mod.font_manager.scan_folder if hasattr(text_mod, "font_manager") else None

    from ezdxf.fonts.fonts import font_manager

    real_scan = font_manager.scan_folder

    def spy_scan(folder):
        nonlocal scan_calls
        scan_calls += 1
        return real_scan(folder)

    monkeypatch.setattr(font_manager, "scan_folder", spy_scan)

    doc = ezdxf.new("R2010")
    st_default_w = doc.styles.add("BIG_DEFAULT_W", font="txt.shx")
    st_default_w.dxf.bigfont = "hztxt.shx"

    apply_font_styles(doc, font_dirs=[font_dir])
    assert doc.styles.get("BIG_DEFAULT_W").dxf.width == pytest.approx(0.78)
    assert scan_calls == 1

    # Second call with same font_dir must reuse _SCANNED_FONT_DIRS cache
    doc2 = ezdxf.new("R2010")
    apply_font_styles(doc2, font_dirs=[font_dir])
    assert scan_calls == 1


# ---------------------------------------------------------------------------
# 3. XREF & DWG header tests
# ---------------------------------------------------------------------------


def test_probe_dwg_header(tmp_path: Path):
    from cadpeek.xrefs import probe_dwg_header

    dwg_tch = tmp_path / "tarch.dwg"
    dwg_tch.write_bytes(b"AC1032" + b"\x00" * 128 + b"TCH_WALL_OBJECT" + b"\x00" * 64)
    info = probe_dwg_header(dwg_tch)
    assert info["is_dwg"] is True
    assert info["version_code"] == "AC1032"
    assert "2018" in str(info["release"])
    assert info["tianzheng_suspected"] is True

    dwg_plain = tmp_path / "plain.dwg"
    dwg_plain.write_bytes(b"AC1027" + b"\x00" * 128)
    info2 = probe_dwg_header(dwg_plain)
    assert info2["is_dwg"] is True
    assert info2["version_code"] == "AC1027"
    assert info2["tianzheng_suspected"] is False

    dxf_file = tmp_path / "not_dwg.dxf"
    dxf_file.write_text("  0\nSECTION\n  0\nEOF\n", encoding="utf-8")
    info3 = probe_dwg_header(dxf_file)
    assert info3["is_dwg"] is False
    assert info3["version_code"] is None
    assert info3["tianzheng_suspected"] is False


def test_find_companion_assets_and_embed_local_xrefs(tmp_path: Path):
    from cadpeek.xrefs import embed_local_xrefs, find_companion_assets

    xref_dir = tmp_path / "xref"
    img_dir = tmp_path / "images"
    xref_dir.mkdir()
    img_dir.mkdir()

    # Create child DXF to be referenced as XREF
    child_doc = ezdxf.new("R2010")
    child_doc.modelspace().add_circle((50, 50), radius=15)
    child_doc.modelspace().add_text("XREF_ENTITY", dxfattribs={"insert": (10, 10), "height": 4})
    child_dxf = xref_dir / "child_plan.dxf"
    child_doc.saveas(child_dxf)

    # Create dummy image in images/
    site_png = img_dir / "site_photo.png"
    site_png.write_bytes(b"\x89PNG\r\n\x1a\n")

    # Build host DXF with Windows-style paths
    host_doc = ezdxf.new("R2010")
    ez_xref.attach(
        host_doc,
        block_name="child_xref",
        filename=r"C:\Users\Engineer\Drawings\child_plan.dxf",
        insert=(100, 200, 0),
    )
    ez_xref.attach(
        host_doc,
        block_name="missing_xref",
        filename=r"D:\Old\never_exists.dwg",
        insert=(0, 0, 0),
    )
    idef_ok = host_doc.add_image_def(r"C:\Users\Alice\Desktop\site_photo.png", size_in_pixel=(10, 10))
    host_doc.modelspace().add_image(insert=(0, 0), size_in_units=(10, 10), image_def=idef_ok)
    idef_miss = host_doc.add_image_def(r"C:\Missing\absent.jpg", size_in_pixel=(10, 10))
    host_doc.modelspace().add_image(insert=(20, 0), size_in_units=(10, 10), image_def=idef_miss)

    host_path = tmp_path / "host.dxf"
    host_doc.saveas(host_path)

    assets = find_companion_assets(host_path, host_doc)
    assert len(assets["resolved_xrefs"]) == 1
    assert Path(assets["resolved_xrefs"][0]["resolved_path"]) == child_dxf
    assert len(assets["missing_xrefs"]) == 1
    assert len(assets["resolved_images"]) == 1
    assert Path(assets["resolved_images"][0]["resolved_path"]) == site_png
    assert len(assets["missing_images"]) == 1

    embedded = embed_local_xrefs(host_doc, [tmp_path, xref_dir])
    assert embedded == ["child_xref"]
    blk = host_doc.blocks.get("child_xref")
    assert not blk.block.is_xref
    assert any(e.dxftype() == "CIRCLE" for e in blk)
    assert any(e.dxftype() == "TEXT" and e.dxf.text == "XREF_ENTITY" for e in blk)

    # Also verify .dwg XREF embedding via convert_dwg_fn
    dwg_xref = xref_dir / "child_dwg.dwg"
    dwg_xref.write_bytes(b"AC1032-placeholder")
    host2 = ezdxf.new("R2010")
    ez_xref.attach(host2, block_name="dwg_xref", filename=r"X:\Ref\child_dwg.dwg", insert=(0, 0, 0))
    embedded2 = embed_local_xrefs(host2, [xref_dir], convert_dwg_fn=lambda p: child_dxf)
    assert embedded2 == ["dwg_xref"]
    assert not host2.blocks.get("dwg_xref").block.is_xref


def test_find_companion_assets_fuzzy_stem_and_chinese_prefix(tmp_path: Path):
    from cadpeek.xrefs import find_companion_assets

    local_png = tmp_path / "开关站施工道路布置示意图.png"
    local_png.write_bytes(b"\x89PNG\r\n\x1a\n")

    host_doc = ezdxf.new("R2010")
    # IMAGEDEF has prefixed/shortened Windows filename missing the "开关站" prefix
    idef = host_doc.add_image_def(
        r"D:\Design\ProjectA\施工道路布置示意图.png",
        size_in_pixel=(100, 100),
    )
    host_doc.modelspace().add_image(insert=(0, 0), size_in_units=(100, 100), image_def=idef)
    host_path = tmp_path / "开关站.dxf"
    host_doc.saveas(host_path)

    assets = find_companion_assets(host_path, host_doc)
    assert len(assets["resolved_images"]) == 1
    assert Path(assets["resolved_images"][0]["resolved_path"]) == local_png.resolve()
    assert assets["missing_images"] == []

    # Also test exact source_stem fallback when image basename differs
    stem_dir = tmp_path / "stem_case"
    stem_dir.mkdir()
    stem_jpg = stem_dir / "主变电站.jpg"
    stem_jpg.write_bytes(b"\xff\xd8\xff\xe0")
    doc2 = ezdxf.new("R2010")
    idef2 = doc2.add_image_def(r"C:\Temp\export_001.jpg", size_in_pixel=(10, 10))
    doc2.modelspace().add_image(insert=(0, 0), size_in_units=(10, 10), image_def=idef2)
    host2 = stem_dir / "主变电站.dxf"
    doc2.saveas(host2)
    assets2 = find_companion_assets(host2, doc2)
    assert len(assets2["resolved_images"]) == 1
    assert Path(assets2["resolved_images"][0]["resolved_path"]) == stem_jpg.resolve()


# ---------------------------------------------------------------------------
# 4. Cache Store & SpatialIndexCache tests
# ---------------------------------------------------------------------------


def test_prune_cache_lru_and_preserves_locks(tmp_path: Path):
    from cadpeek.cache_store import prune_cache

    old_dxf = tmp_path / "old.dxf"
    mid_sqlite = tmp_path / "mid.v4.sqlite"
    new_jpg = tmp_path / "new.jpg"
    lock_file = tmp_path / "keep.lock"

    old_dxf.write_bytes(b"a" * 600)
    mid_sqlite.write_bytes(b"b" * 600)
    new_jpg.write_bytes(b"c" * 600)
    lock_file.write_bytes(b"lock" * 100)

    now = time.time()
    os.utime(old_dxf, (now - 300, now - 300))
    os.utime(mid_sqlite, (now - 200, now - 200))
    os.utime(new_jpg, (now - 100, now - 100))
    os.utime(lock_file, (now - 500, now - 500))

    # Budget 1000 bytes -> must evict old_dxf and mid_sqlite, keep new_jpg and lock_file
    prune_cache(tmp_path, max_bytes=1000)
    assert not old_dxf.exists()
    assert not mid_sqlite.exists()
    assert new_jpg.exists()
    assert lock_file.exists()

    # max_bytes <= 0 disables pruning
    prune_cache(tmp_path, max_bytes=0)
    assert new_jpg.exists()
    assert lock_file.exists()


def test_ensure_dxf_concurrency_lock(tmp_path: Path, monkeypatch: pytest.MonkeyPatch):
    from cadpeek import cache_store

    dwg = tmp_path / "sample.dwg"
    dwg.write_bytes(b"AC1032-dummy-dwg-content")
    cdir = tmp_path / "cache"

    # Build a valid DXF with \M+5 escape to serve as mock ODA output
    sample_doc = ezdxf.new("R2010")
    sample_doc.modelspace().add_text(r"\M+5B1AC\M+5C6C6", dxfattribs={"insert": (0, 0), "height": 5})
    template_dxf = tmp_path / "oda_template.dxf"
    sample_doc.saveas(template_dxf)

    call_count = 0
    count_lock = threading.Lock()

    def fake_run(cmd, env=None, capture_output=True, text=True, timeout=240):
        nonlocal call_count
        with count_lock:
            call_count += 1
        time.sleep(0.15)
        out_dir = Path(cmd[4])
        shutil.copy2(template_dxf, out_dir / "input.dxf")

        class _Res:
            returncode = 0
            stdout = ""
            stderr = ""

        return _Res()

    monkeypatch.setattr(cache_store, "find_oda_binary", lambda: Path("/usr/bin/ODAFileConverter"))
    monkeypatch.setattr(shutil, "which", lambda name: "/usr/bin/xvfb-run" if name == "xvfb-run" else None)
    monkeypatch.setattr(cache_store.subprocess, "run", fake_run)

    results: list[tuple[Path, str]] = []
    errors: list[BaseException] = []

    def worker():
        try:
            results.append(cache_store.ensure_dxf(dwg, cache_dir=cdir))
        except BaseException as exc:
            errors.append(exc)

    t1 = threading.Thread(target=worker)
    t2 = threading.Thread(target=worker)
    t1.start()
    t2.start()
    t1.join(timeout=10)
    t2.join(timeout=10)

    assert not errors
    assert len(results) == 2
    assert call_count == 1
    assert results[0] == results[1]
    cached_dxf, sig = results[0]
    assert cached_dxf.exists()
    assert "爆破" in cached_dxf.read_text(encoding="utf-8")


def test_spatial_index_cache_rtree_and_invalidation(tmp_path: Path):
    from cadpeek.cache_store import SpatialIndexCache

    cdir = tmp_path / "cache"
    sig = "abcdef1234567890"
    layout = "Model"
    db_file = SpatialIndexCache.db_path(cdir, sig, layout)
    assert db_file.name.endswith(".v4.sqlite")

    entity_rows = [
        {"handle": "H1", "dxftype": "LINE", "layer": "WALL", "aci": 7, "minx": 0.0, "miny": 0.0, "maxx": 100.0, "maxy": 10.0},
        {"handle": "H2", "dxftype": "CIRCLE", "layer": "AXIS", "aci": 1, "minx": 500.0, "miny": 500.0, "maxx": 550.0, "maxy": 550.0},
        {"handle": "H3", "dxftype": "LWPOLYLINE", "layer": "DOOR", "aci": 3, "minx": 80.0, "miny": 5.0, "maxx": 120.0, "maxy": 40.0},
    ]
    text_rows = [
        {"x": 15.0, "y": 25.0, "layer": "TEXT", "aci": 7, "height": 3.5, "etype": "TEXT", "text": "爆破参数表"},
        {"x": 510.0, "y": 520.0, "layer": "TEXT", "aci": 2, "height": 5.0, "etype": "MTEXT", "text": "Φ(Ⅲ)16@200"},
    ]
    payload = {"layout": layout, "text_count": 2, "geometry": {"bbox": {"xmin": 0, "ymin": 0, "xmax": 550, "ymax": 550}}}

    SpatialIndexCache.write_atomic(db_file, sig, layout, entity_rows, text_rows, payload)
    assert db_file.exists()

    loaded = SpatialIndexCache.load_valid(db_file, sig, layout)
    assert loaded == payload
    assert SpatialIndexCache.load_valid(db_file, "wrongsig", layout) is None
    assert SpatialIndexCache.load_valid(db_file, sig, "OtherLayout") is None

    handles = SpatialIndexCache.query_handles_in_bbox(db_file, 90.0, 0.0, 110.0, 20.0)
    assert handles == {"H1", "H3"}

    hits = SpatialIndexCache.search_texts(db_file, r"爆破")
    assert len(hits) == 1
    assert hits[0]["text"] == "爆破参数表"
    assert hits[0]["etype"] == "TEXT"


def test_spatial_index_query_overview_handles_culls_subpixel_polys_and_hatches(tmp_path: Path):
    from cadpeek.cache_store import SpatialIndexCache

    db_file = SpatialIndexCache.db_path(tmp_path / "cache", "sig1234567890abc", "Model")
    entity_rows = [
        {"handle": "T1", "dxftype": "TEXT", "layer": "ANNO", "aci": 7, "minx": 1.0, "miny": 1.0, "maxx": 2.0, "maxy": 2.0},
        {"handle": "I1", "dxftype": "INSERT", "layer": "BLK", "aci": 7, "minx": 5.0, "miny": 5.0, "maxx": 6.0, "maxy": 6.0},
        {"handle": "L1", "dxftype": "LINE", "layer": "WALL", "aci": 7, "minx": 0.0, "miny": 0.0, "maxx": 1.0, "maxy": 0.0},
        {"handle": "P_TINY", "dxftype": "LWPOLYLINE", "layer": "TOPO", "aci": 8, "minx": 10.0, "miny": 10.0, "maxx": 14.0, "maxy": 13.0},
        {"handle": "H_TINY", "dxftype": "HATCH", "layer": "HATCH", "aci": 8, "minx": 20.0, "miny": 20.0, "maxx": 25.0, "maxy": 25.0},
        {"handle": "PT_TINY", "dxftype": "POINT", "layer": "PTS", "aci": 8, "minx": 30.0, "miny": 30.0, "maxx": 30.0, "maxy": 30.0},
        {"handle": "P_BIG", "dxftype": "LWPOLYLINE", "layer": "FRAME", "aci": 7, "minx": 0.0, "miny": 0.0, "maxx": 100.0, "maxy": 5.0},
        {"handle": "H_BIG", "dxftype": "HATCH", "layer": "FILL", "aci": 3, "minx": 0.0, "miny": 0.0, "maxx": 5.0, "maxy": 60.0},
    ]
    SpatialIndexCache.write_atomic(db_file, "sig1234567890abc", "Model", entity_rows, [], {"layout": "Model"})

    kept = SpatialIndexCache.query_overview_handles(db_file, min_span=20.0)
    assert kept == {"T1", "I1", "L1", "P_BIG", "H_BIG"}
