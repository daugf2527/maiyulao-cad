# -*- coding: utf-8 -*-
"""End-to-end v4.0 integration tests: R*Tree cache hit, norm crop fidelity, tables+XREF, CLI."""

from __future__ import annotations

import json
import os
import subprocess
import sys
from pathlib import Path


def _cli_subproc_env(cache_dir: Path) -> dict[str, str]:
    env = {"CADPEEK_CACHE_DIR": str(cache_dir), "PATH": "/usr/bin:/bin"}
    src_dir = str(Path(__file__).resolve().parents[1] / "src")
    py_path = os.environ.get("PYTHONPATH", "").strip()
    if py_path:
        parts = [p for p in py_path.split(os.pathsep) if p]
        if src_dir not in parts:
            parts.insert(0, src_dir)
        env["PYTHONPATH"] = os.pathsep.join(parts)
    else:
        env["PYTHONPATH"] = src_dir
    return env

import pytest

ezdxf = pytest.importorskip("ezdxf")
from ezdxf.entities.acad_table import AcadTable
pytest.importorskip("PIL")
from PIL import Image


def _make_acad_table_dxf(path: Path) -> None:
    """Create a valid DXF containing both an ACAD_TABLE and a LINE+TEXT grid table + XREF."""
    xref_doc = ezdxf.new("R2010")
    xmsp = xref_doc.modelspace()
    xmsp.add_line((10, 10), (90, 10))
    xmsp.add_text("外参构件", dxfattribs={"insert": (20, 20), "height": 5.0})
    xref_doc.saveas(path.parent / "xref_part.dxf")

    doc = ezdxf.new("R2010")
    msp = doc.modelspace()

    # 1. Native ACAD_TABLE via *T1 block
    tbl_blk = doc.blocks.new("*T1")
    tbl_blk.add_mtext("设备编号", dxfattribs={"insert": (20, 480), "char_height": 4})
    tbl_blk.add_mtext("设备名称", dxfattribs={"insert": (80, 480), "char_height": 4})
    tbl_blk.add_mtext("P-101", dxfattribs={"insert": (20, 460), "char_height": 4})
    tbl_blk.add_mtext("循环水泵", dxfattribs={"insert": (80, 460), "char_height": 4})
    tbl_blk.add_lwpolyline([(10, 450), (130, 450), (130, 490), (10, 490)], close=True)

    tbl = AcadTable.new(doc=doc)
    tbl.dxf.geometry = "*T1"
    tbl.dxf.insert = (0, 0)
    doc.entitydb.add(tbl)
    msp.entity_space.add(tbl)
    tbl.set_owner(msp.layout_key)

    # 2. LINE+TEXT 3x3 grid table at X=[200..350], Y=[300..390]
    xs = [200, 250, 300, 350]
    ys = [300, 330, 360, 390]
    for y in ys:
        msp.add_line((xs[0], y), (xs[-1], y))
    for x in xs:
        msp.add_line((x, ys[0]), (x, ys[-1]))
    cells = [
        ("材料", "规格", "数量"),
        ("钢筋", "HRB400", "120"),
        ("混凝土", "C30", "45"),
    ]
    for r_i, row in enumerate(cells):
        cy = 375 - r_i * 30
        for c_i, val in enumerate(row):
            cx = 215 + c_i * 50
            msp.add_text(val, dxfattribs={"insert": (cx, cy), "height": 5.0})

    # 3. Local XREF attachment
    doc.add_xref_def(filename="xref_part.dxf", name="XREF_PART")
    msp.add_blockref("XREF_PART", (0, 0))

    # 4. Extra dimension and text for search
    msp.add_text(r"\M+5B1AC\M+5C6C6参数总说明", dxfattribs={"insert": (20, 120), "height": 6.0})
    msp.add_aligned_dim(p1=(20, 80), p2=(120, 80), distance=15).render()

    doc.saveas(path)


def test_public_exports_and_version():
    import cadpeek

    semver = tuple(int(x) for x in cadpeek.__version__.split("-")[0].split("."))
    assert semver >= (8, 0, 0)
    for sym in (
        "inspect_cad",
        "search_cad",
        "crop_cad",
        "export_frames",
        "export_pdf",
        "ensure_dxf",
        "decode_cad_text",
        "doctor",
        "SpatialIndexCache",
        "norm_to_world",
        "world_to_norm",
    ):
        assert hasattr(cadpeek, sym), f"Missing public export: {sym}"


def test_inspect_and_search_cache_hit_skips_ezdxf_readfile(tmp_path: Path, monkeypatch):
    pytest.importorskip("shapely")
    pytest.importorskip("pymupdf")
    from cadpeek import inspect_cad, search_cad

    dxf_path = tmp_path / "cached_sample.dxf"
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_lwpolyline([(0, 0), (400, 0), (400, 300), (0, 300)], close=True)
    msp.add_text("爆破孔参数表", dxfattribs={"insert": (50, 220), "height": 10})
    msp.add_text("锚杆间距 200mm", dxfattribs={"insert": (50, 140), "height": 8})
    msp.add_circle((200, 150), 30)
    msp.add_circle((200, 150), 60)
    doc.saveas(dxf_path)

    calls = {"readfile": 0}
    real_readfile = ezdxf.readfile

    def spy_readfile(*args, **kwargs):
        calls["readfile"] += 1
        return real_readfile(*args, **kwargs)

    monkeypatch.setattr(ezdxf, "readfile", spy_readfile)

    cdir = tmp_path / "cache"
    preview_jpg = tmp_path / "preview.jpg"
    info1 = inspect_cad(dxf_path, preview=preview_jpg, engine="ezdxf", cache_dir=cdir)
    assert calls["readfile"] == 1
    assert preview_jpg.exists() and preview_jpg.stat().st_size > 1000
    assert Path(info1["cache_sqlite"]).is_file()
    for key in ("probe", "assets", "embedded_xrefs", "cache_sqlite"):
        assert key in info1

    # Second inspect with layout="auto" and no_preview=True MUST hit SQLite cache without ezdxf.readfile
    info2 = inspect_cad(dxf_path, layout="auto", no_preview=True, engine="ezdxf", cache_dir=cdir)
    assert calls["readfile"] == 1
    assert info2["text_count"] == info1["text_count"]
    assert info2["cache_sqlite"] == info1["cache_sqlite"]

    # Second inspect WITH existing preview on disk ALSO skips ezdxf.readfile
    info3 = inspect_cad(dxf_path, layout="auto", preview=preview_jpg, engine="ezdxf", cache_dir=cdir)
    assert calls["readfile"] == 1
    assert info3["preview_jpg"] == str(preview_jpg.resolve())

    # search_cad MUST query .v4.sqlite without calling ezdxf.readfile
    hits = search_cad(dxf_path, "爆破", cache_dir=cdir)
    assert calls["readfile"] == 1
    assert len(hits["text_hits"]) == 1
    assert hits["crop_cmd"] and "cadpeek crop" in hits["crop_cmd"]
    assert "table_hits" in hits


def test_crop_norm_62k_entities_preserves_hatch_and_dashed_line(tmp_path: Path):
    from cadpeek import crop_cad, inspect_cad, world_to_norm

    dxf_path = tmp_path / "mega62k.dxf"
    doc = ezdxf.new("R2010")
    doc.linetypes.add("DASHED", pattern=[12.0, 8.0, -4.0])
    msp = doc.modelspace()

    # Outer drawing bounds [0..1000] x [0..1000] with 61,950 dense background lines
    msp.add_lwpolyline([(0, 0), (1000, 0), (1000, 1000), (0, 1000)], close=True)
    for i in range(61950):
        x0 = (i % 500) * 1.1 + 10.0
        y0 = (i // 500) * 1.1 + 10.0
        msp.add_line((x0, y0), (x0 + 0.8, y0))

    # Detail area at [750..950] x [750..950] (top-right in world => top-right in norm)
    hatch = msp.add_hatch(color=1)
    hatch.paths.add_polyline_path([(770, 770), (880, 770), (880, 880), (770, 880)], is_closed=True)
    hatch.set_pattern_fill("ANSI31", scale=4.0, angle=45.0)
    msp.add_line((760, 910), (940, 910), dxfattribs={"linetype": "DASHED", "color": 5})
    msp.add_text("详图A", dxfattribs={"insert": (780, 920), "height": 12})
    doc.saveas(dxf_path)

    cdir = tmp_path / "cache"
    info = inspect_cad(dxf_path, no_preview=True, cache_dir=cdir)
    assert info["geometry"]["visible_entities"] > 61000
    view_bbox = info["geometry"]["bbox"]

    nb = world_to_norm((750, 750, 950, 950), view_bbox)
    crop_out = tmp_path / "norm_crop.jpg"
    res = crop_cad(dxf_path, norm_bbox=nb, out=crop_out, grid=True, cache_dir=cdir)
    assert res.exists() and res.stat().st_size > 2000

    with Image.open(res) as im:
        rgb = im.convert("RGB")
        non_white = sum(1 for r, g, b in rgb.get_flattened_data() if r < 245 or g < 245 or b < 245)
        assert non_white > 1500, f"Crop appears empty/downgraded (non_white={non_white})"


def test_inspect_both_acad_table_and_grid_table_plus_xref_and_grid(tmp_path: Path):
    from cadpeek import inspect_cad

    dxf_path = tmp_path / "tables_xref.dxf"
    _make_acad_table_dxf(dxf_path)

    cdir = tmp_path / "cache"
    preview_jpg = tmp_path / "tables_preview.jpg"
    info = inspect_cad(dxf_path, preview=preview_jpg, grid=True, cache_dir=cdir)

    assert "XREF_PART" in info["embedded_xrefs"]
    assert info["grid_tables"] >= 1
    sources = {t.get("source") for t in info["tables"]}
    assert "acad_table" in sources
    assert "line_grid" in sources
    assert preview_jpg.exists() and preview_jpg.stat().st_size > 2000
    assert any("爆破参数总说明" in r["line"] for r in info["text_rows"])


def test_cli_smoke_v4(tmp_path: Path):
    dxf_path = tmp_path / "cli_sample.dxf"
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_lwpolyline([(0, 0), (500, 0), (500, 400), (0, 400)], close=True)
    msp.add_text("隧道断面图", dxfattribs={"insert": (100, 250), "height": 14})
    doc.saveas(dxf_path)

    cdir = tmp_path / "cli_cache"
    env = _cli_subproc_env(cdir)

    help_res = subprocess.run(
        [sys.executable, "-m", "cadpeek.cli", "--help"],
        capture_output=True, text=True, check=True, env=env,
    )
    assert "mcp" in help_res.stdout and "serve" in help_res.stdout

    ins_res = subprocess.run(
        [sys.executable, "-m", "cadpeek.cli", "inspect", str(dxf_path), "--json", "--grid", "--no-index"],
        capture_output=True, text=True, check=True, env=env,
    )
    ins_data = json.loads(ins_res.stdout)
    assert ins_data["text_count"] >= 1
    assert Path(ins_data["preview_jpg"]).exists()

    srch_res = subprocess.run(
        [sys.executable, "-m", "cadpeek.cli", "search", str(dxf_path), "断面", "--json"],
        capture_output=True, text=True, check=True, env=env,
    )
    srch_data = json.loads(srch_res.stdout)
    assert len(srch_data["text_hits"]) == 1

    crop_out = tmp_path / "cli_crop.jpg"
    subprocess.run(
        [
            sys.executable, "-m", "cadpeek.cli", "crop", str(dxf_path),
            "--norm", "100,100,900,900", "--grid", "-o", str(crop_out),
        ],
        capture_output=True, text=True, check=True, env=env,
    )
    assert crop_out.exists() and crop_out.stat().st_size > 1500


def test_cli_warm_cache_fast_path_under_500ms_and_zero_heavy_imports(tmp_path: Path):
    import time

    dxf_path = tmp_path / "fast_cli.dxf"
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_lwpolyline([(0, 0), (500, 0), (500, 400), (0, 400)], close=True)
    msp.add_text("主变开关站平面图", dxfattribs={"insert": (80, 220), "height": 12})
    doc.saveas(dxf_path)

    cdir = tmp_path / "fast_cache"
    env = _cli_subproc_env(cdir)

    # Cold populate cache
    cold_res = subprocess.run(
        [sys.executable, "-m", "cadpeek.cli", "inspect", str(dxf_path), "--no-preview", "--json"],
        capture_output=True, text=True, check=True, env=env,
    )
    cold_json = json.loads(cold_res.stdout)

    # Warm CLI `search` subprocess must complete in < 0.5s
    t0 = time.perf_counter()
    srch_res = subprocess.run(
        [sys.executable, "-m", "cadpeek.cli", "search", str(dxf_path), "开关站", "--json"],
        capture_output=True, text=True, check=True, env=env,
    )
    elapsed = time.perf_counter() - t0
    assert elapsed < 0.5, f"Warm CLI search took {elapsed:.3f}s (expected < 0.5s)"
    srch_json = json.loads(srch_res.stdout)
    assert len(srch_json["text_hits"]) == 1

    # Warm CLI `inspect --no-preview` subprocess must match cold schema & skip ezdxf/shapely/pymupdf
    warm_res = subprocess.run(
        [sys.executable, "-m", "cadpeek.cli", "inspect", str(dxf_path), "--no-preview", "--json"],
        capture_output=True, text=True, check=True, env=env,
    )
    warm_json = json.loads(warm_res.stdout)
    assert warm_json["text_count"] == cold_json["text_count"]
    assert warm_json["active_layout"] == cold_json["active_layout"]
    assert warm_json["preview_jpg"] is None

    # Verify zero heavy imports when running warm search fast-path
    probe_code = (
        "import sys; sys.argv=['cadpeek', 'search', "
        f"{str(dxf_path)!r}, '开关站', '--json']; "
        "from cadpeek.cli import main; main(); "
        "heavy=[m for m in ('ezdxf','shapely','pymupdf','numpy') if m in sys.modules]; "
        "assert not heavy, f'Loaded heavy modules: {heavy}'"
    )
    subprocess.run([sys.executable, "-c", probe_code], capture_output=True, text=True, check=True, env=env)


def test_export_frames_auto_falls_back_to_richest_paperspace(tmp_path: Path):
    from cadpeek import export_frames

    dxf_path = tmp_path / "ps_frames.dxf"
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    # ModelSpace has 1 outer frame + texts (so resolve_layout picks Model, yielding 1 frame <= 1)
    msp.add_lwpolyline([(0, 0), (800, 0), (800, 600), (0, 600)], close=True)
    for idx, label in enumerate(["模型空间标题", "总平面", "比例1:500", "注释A"]):
        msp.add_text(label, dxfattribs={"insert": (50, 100 + idx * 40), "height": 10})

    # PaperSpace Layout1 has 2 distinct frames + >= 20 entities
    ps1 = doc.layouts.new("SheetSet")
    ps1.add_lwpolyline([(0, 0), (420, 0), (420, 297), (0, 297)], close=True)
    ps1.add_lwpolyline([(500, 0), (920, 0), (920, 297), (500, 297)], close=True)
    for k in range(5):
        ps1.add_text(f"图纸一-{k}", dxfattribs={"insert": (40 + k * 20, 150), "height": 8})
        ps1.add_text(f"图纸二-{k}", dxfattribs={"insert": (540 + k * 20, 150), "height": 8})
    for k in range(10):
        ps1.add_line((20, 20 + k * 10), (100, 20 + k * 10))
    doc.saveas(dxf_path)

    # Rust engine detects frames accurately on both Model and explicit PaperSpace layout
    res_rust = export_frames(dxf_path, layout="auto", cache_dir=tmp_path / "cache_rust")
    assert res_rust["layout"] == "Model"
    assert len(res_rust["frames"]) == 1

    res_ps = export_frames(dxf_path, layout="SheetSet", cache_dir=tmp_path / "cache_rust")
    assert res_ps["layout"] == "SheetSet"
    assert len(res_ps["frames"]) == 2

    # Legacy ezdxf auto-fallback chooses richest PaperSpace when Model has <= 1 frame
    pytest.importorskip("shapely")
    pytest.importorskip("pymupdf")
    res_ez = export_frames(dxf_path, layout="auto", engine="ezdxf", cache_dir=tmp_path / "cache_ez")
    assert res_ez["layout"] == "SheetSet"
    assert len(res_ez["frames"]) == 2


def test_cli_negative_bbox_space_separated_and_search_emits_equals(tmp_path: Path):
    from cadpeek import search_cad

    dxf_path = tmp_path / "neg_coords.dxf"
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_lwpolyline([(-80, -80), (80, -80), (80, 80), (-80, 80)], close=True)
    msp.add_text("负坐标断面", dxfattribs={"insert": (-30, -20), "height": 8.0})
    doc.saveas(dxf_path)

    cdir = tmp_path / "neg_cache"
    res = search_cad(dxf_path, "负坐标", cache_dir=cdir)
    assert res["crop_cmd"] is not None
    assert "--bbox=-" in res["crop_cmd"]
    assert "--bbox -" not in res["crop_cmd"]
    assert all("--bbox=" in h["crop_cmd"] for h in res["text_hits"])

    env = _cli_subproc_env(cdir)
    srch_cli = subprocess.run(
        [sys.executable, "-m", "cadpeek.cli", "search", str(dxf_path), "负坐标"],
        capture_output=True, text=True, check=True, env=env,
    )
    assert "--bbox=-" in srch_cli.stdout
    assert "--bbox -" not in srch_cli.stdout

    srch_json_cli = subprocess.run(
        [sys.executable, "-m", "cadpeek.cli", "search", str(dxf_path), "负坐标", "--json"],
        capture_output=True, text=True, check=True, env=env,
    )
    srch_data = json.loads(srch_json_cli.stdout)
    assert "--bbox=-" in srch_data["crop_cmd"]

    crop_space = tmp_path / "neg_space.jpg"
    res_space = subprocess.run(
        [
            sys.executable, "-m", "cadpeek.cli", "crop", str(dxf_path),
            "--bbox", "-50,-50,50,50", "-o", str(crop_space),
        ],
        capture_output=True, text=True, env=env,
    )
    assert res_space.returncode == 0, res_space.stderr
    assert crop_space.exists() and crop_space.stat().st_size > 1000

    crop_eq = tmp_path / "neg_eq.jpg"
    res_eq = subprocess.run(
        [
            sys.executable, "-m", "cadpeek.cli", "crop", str(dxf_path),
            "--bbox=-50,-50,50,50", "-o", str(crop_eq),
        ],
        capture_output=True, text=True, env=env,
    )
    assert res_eq.returncode == 0, res_eq.stderr
    assert crop_eq.exists() and crop_eq.stat().st_size > 1000


def test_query_overview_handles_bbox_and_crop_cad_lod_downgrade_over_15k(tmp_path: Path, monkeypatch):
    from cadpeek import SpatialIndexCache, crop_cad, inspect_cad
    import cadpeek.core as core_mod

    dxf_path = tmp_path / "lod_bbox.dxf"
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_lwpolyline([(0, 0), (1000, 0), (1000, 1000), (0, 1000)], close=True)

    # Inside bbox (0..100, 0..100): one large hatch (>= 5), one tiny hatch (< 5), one text
    h_big = msp.add_hatch(color=1)
    h_big.paths.add_polyline_path([(10, 10), (40, 10), (40, 40), (10, 40)], is_closed=True)
    h_small = msp.add_hatch(color=2)
    h_small.paths.add_polyline_path([(60, 60), (61, 60), (61, 61), (60, 61)], is_closed=True)
    txt_in = msp.add_text("区内标注", dxfattribs={"insert": (20, 75), "height": 4.0})

    # Outside bbox at (500..600, 500..600)
    h_out = msp.add_hatch(color=3)
    h_out.paths.add_polyline_path([(500, 500), (600, 500), (600, 600), (500, 600)], is_closed=True)
    txt_out = msp.add_text("区外标注", dxfattribs={"insert": (520, 520), "height": 10.0})
    doc.saveas(dxf_path)

    cdir = tmp_path / "lod_cache"
    info = inspect_cad(dxf_path, no_preview=True, cache_dir=cdir)
    db_path = Path(info["cache_sqlite"])

    ov_handles = SpatialIndexCache.query_overview_handles(db_path, min_span=5.0, bbox=(0.0, 0.0, 100.0, 100.0))
    assert h_big.dxf.handle in ov_handles
    assert txt_in.dxf.handle in ov_handles
    assert h_small.dxf.handle not in ov_handles
    assert h_out.dxf.handle not in ov_handles
    assert txt_out.dxf.handle not in ov_handles

    # Spy on crop_cad when query_handles_in_bbox returns > 15,000 handles
    pytest.importorskip("shapely")
    pytest.importorskip("pymupdf")
    huge_handles = {f"H{i}" for i in range(15005)}
    recorded: list[dict[str, object]] = []
    overview_calls: list[dict[str, object]] = []
    real_overview = SpatialIndexCache.query_overview_handles

    monkeypatch.setattr(SpatialIndexCache, "query_handles_in_bbox", staticmethod(lambda *a, **kw: set(huge_handles)))

    def spy_overview(db_p, min_span, *args, bbox=None, **kwargs):
        overview_calls.append({"min_span": min_span, "bbox": bbox})
        return real_overview(db_p, min_span, *args, bbox=bbox, **kwargs)

    monkeypatch.setattr(SpatialIndexCache, "query_overview_handles", staticmethod(spy_overview))

    def spy_render(doc_obj, ly_obj, out_p, **kwargs):
        recorded.append(dict(kwargs))
        Path(out_p).parent.mkdir(parents=True, exist_ok=True)
        Path(out_p).write_bytes(b"fakejpg")
        return Path(out_p)

    monkeypatch.setattr(core_mod, "render_layout", spy_render)

    out1 = tmp_path / "huge_crop.jpg"
    crop_cad(dxf_path, bbox=(0, 0, 200, 200), out=out1, engine="pymupdf", cache_dir=cdir)
    assert len(overview_calls) == 1
    assert overview_calls[0]["min_span"] == pytest.approx(200.0 * 0.0004)
    assert overview_calls[0]["bbox"] == pytest.approx((-30.0, -30.0, 230.0, 230.0))
    assert recorded[-1]["preserve_hatch_and_lines"] is False
    assert recorded[-1]["spatial_handles"] != huge_handles

    # full_hatch=True keeps preserve_hatch_and_lines=True and skips LOD overview culling
    out2 = tmp_path / "huge_crop_full.jpg"
    crop_cad(dxf_path, bbox=(0, 0, 200, 200), out=out2, engine="pymupdf", full_hatch=True, cache_dir=cdir)
    assert len(overview_calls) == 1
    assert recorded[-1]["preserve_hatch_and_lines"] is True
    assert recorded[-1]["spatial_handles"] == huge_handles

    # <= 15,000 handles keeps preserve_hatch_and_lines=True
    small_handles = {f"S{i}" for i in range(15000)}
    monkeypatch.setattr(SpatialIndexCache, "query_handles_in_bbox", staticmethod(lambda *a, **kw: set(small_handles)))
    out3 = tmp_path / "small_crop.jpg"
    crop_cad(dxf_path, bbox=(0, 0, 200, 200), out=out3, engine="pymupdf", cache_dir=cdir)
    assert len(overview_calls) == 1
    assert recorded[-1]["preserve_hatch_and_lines"] is True
    assert recorded[-1]["spatial_handles"] == small_handles
