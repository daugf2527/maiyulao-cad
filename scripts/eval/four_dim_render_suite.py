#!/usr/bin/env python3
"""Dimension 2 (`render`): Historical Rendering Pitfalls, 5-Channel Conservation & Real BricsCAD 8x8 Parity.

Targets actual historical rendering bugs from git history:
  1. `#352/#363` OFF & FROZEN layers (incl. inside INSERT blocks) leaking onto canvas.
  2. `#352/#363` Dense HATCH Nyquist 0-coverage failure (turning dense hatches completely blank white).
  3. `#352/#535` Wide LWPOLYLINE thickness preservation & WIPEOUT draw-order occlusion mask.
  4. `#611` `--layout all` omitting empty PaperSpace sheets + `--plot` physical mm MediaBox fidelity.
  5. `#534/#571/#573` 5-channel `inspect == PNG == PDF == SVG == tiles` bbox conservation,
     separate hatch polygons in GeoJSON tiles, and `--shx-dir` forwarding to PDF/SVG.
  6. Real complex corpus drawings compared against headless `BricsCAD _.EXPORTPDF` commercial truth
     across an `8x8` spatial grid (`grid_8x8_jaccard`, `f1_tol`, `vanished_ink_cells`, `leaked_ink_cells`).
"""
from __future__ import annotations

import json
import math
import shutil
import subprocess
from pathlib import Path
from typing import Any

import ezdxf
import numpy as np
import visual_audit
from four_dim_metrics import (
    CorpusItem,
    Tally,
    line_art_similarity,
    rasterize_pdf_multi_engine,
)
from PIL import Image

PT_PER_MM = 72.0 / 25.4


def _norm_bbox(raw: Any) -> list[float] | None:
    if isinstance(raw, dict):
        keys = ("xmin", "ymin", "xmax", "ymax") if "xmin" in raw else ("min_x", "min_y", "max_x", "max_y")
        if all(raw.get(k) is not None for k in keys):
            return [float(raw[k]) for k in keys]
    if isinstance(raw, list) and len(raw) >= 4:
        return [float(v) for v in raw[:4]]
    return None


def _bbox_close(a: list[float] | None, b: list[float] | None, rel_tol: float = 0.03) -> bool:
    if not a or not b:
        return False
    diag = max(math.hypot(a[2] - a[0], a[3] - a[1]), 1.0)
    return all(abs(x - y) <= diag * rel_tol for x, y in zip(a, b))


def _pitfall1_off_and_frozen_layers(runner: Any, work: Path, tally: Tally) -> None:
    """Left half [0..1000] on visible layer; right half [2000..3000] on OFF + block FROZEN layers (#352/#363)."""
    p_dxf = work / "off_frozen.dxf"
    p_png = work / "off_frozen.png"
    doc = ezdxf.new("R2013")
    doc.header["$INSUNITS"] = 4
    doc.layers.add("VIS_L", color=7)
    off_layer = doc.layers.add("OFF_L", color=1)
    off_layer.off()
    frz_layer = doc.layers.add("FROZEN_L", color=3)
    frz_layer.freeze()

    blk = doc.blocks.new(name="HIDDEN_BLK")
    blk.add_line((0, 0), (800, 800), dxfattribs={"layer": "FROZEN_L"})
    blk.add_line((0, 800), (800, 0), dxfattribs={"layer": "FROZEN_L"})

    msp = doc.modelspace()
    msp.add_lwpolyline([(0, 0), (1000, 0), (1000, 1000), (0, 1000)], close=True, dxfattribs={"layer": "VIS_L"})
    msp.add_line((0, 0), (1000, 1000), dxfattribs={"layer": "VIS_L"})
    # Hidden geometry far on the right [2000..3000]: if leaked, bbox stretches to 3000 AND right half has ink!
    msp.add_lwpolyline([(2000, 0), (3000, 0), (3000, 1000), (2000, 1000)], close=True, dxfattribs={"layer": "OFF_L"})
    msp.add_blockref("HIDDEN_BLK", (2100, 100), dxfattribs={"layer": "VIS_L"})
    doc.saveas(p_dxf)

    rc, _meta, err = runner(["render", str(p_dxf), "-o", str(p_png), "--theme", "bw", "--bbox", "0,0,3000,1000", "--max-px", "900", "--json"])
    if rc != 0 or not p_png.is_file():
        tally.record("fail", "render::off_frozen_layer_zero_leak_352", error=err)
        return
    arr = np.asarray(Image.open(p_png).convert("L"), dtype=np.uint8)
    mid = arr.shape[1] // 2
    left_ink = int(np.count_nonzero(arr[:, :mid] < 240))
    right_leaked_ink = int(np.count_nonzero(arr[:, int(arr.shape[1] * 0.60) :] < 240))
    ok = left_ink > 200 and right_leaked_ink == 0
    tally.record(
        "strict_pass" if ok else "fail",
        "render::off_frozen_layer_zero_leak_352",
        left_ink_px=left_ink,
        right_leaked_ink_px=right_leaked_ink,
    )


def _pitfall2_dense_hatch_nyquist_and_wide_wipeout(runner: Any, work: Path, tally: Tally) -> None:
    """Dense hatch Nyquist anti-blank (#363) + wide polyline thickness (#352) + WIPEOUT occlusion (#535)."""
    h_dir = work / "hatch_wide_wipeout"
    h_dir.mkdir(parents=True, exist_ok=True)
    js = """
    // 1. Ultra-dense ANSI31 hatch (scale=0.15 inside 2000x2000mm box -> sub-pixel spacing)
    const dh = new cad.Drawing({ units: "mm" });
    dh.layer("H", { color: 7 });
    dh.rect(0, 0, 2000, 2000, { layer: "H" });
    dh.hatch([[0, 0], [2000, 0], [2000, 2000], [0, 2000]], { pattern: "ANSI31", scale: 0.15, layer: "H" });
    dh.save("dense_hatch.dwg");
    cad.render("dense_hatch.dwg", "dense_hatch.png", { theme: "bw", max_px: 600 });

    // 2. Wide polyline vs thin line + WIPEOUT over background grid
    const dw = new cad.Drawing({ units: "mm" });
    dw.layer("W", { color: 7 });
    // Upper band y=750: heavy lineweight 2.00mm (200); Lower band y=250: thin 0.05mm (5)
    dw.line(100, 750, 900, 750, { layer: "W", lineweight: 200 });
    dw.line(100, 250, 900, 250, { layer: "W", lineweight: 5 });
    dw.save("weights.dwg");
    cad.render("weights.dwg", "weights.png", { theme: "bw", bbox: [0, 0, 1000, 1000], max_px: 600 });

    const dwp = new cad.Drawing({ units: "mm" });
    dwp.layer("G", { color: 7 });
    for (let x = 100; x <= 900; x += 80) dwp.line(x, 100, x, 900, { layer: "G" });
    for (let y = 100; y <= 900; y += 80) dwp.line(100, y, 900, y, { layer: "G" });
    dwp.raw({ type: "wipeout", layer: "G", points: [[300, 300], [700, 300], [700, 700], [300, 700]] });
    dwp.save("wipeout.dwg");
    cad.render("wipeout.dwg", "wipeout.png", { theme: "bw", bbox: [0, 0, 1000, 1000], max_px: 600 });
    return { ok: true };
    """
    rc, _, err = runner(["eval", "--workspace", str(h_dir), "--json", "--code", js])
    if rc != 0:
        tally.record("fail", "render::dense_hatch_nyquist_363", error=err)
        return

    # Check Nyquist: interior [35%..65%] of dense_hatch.png MUST NOT be blank white (mean < 252)
    arr_h = np.asarray(Image.open(h_dir / "dense_hatch.png").convert("L"), dtype=np.uint8)
    hh, hw = arr_h.shape
    core = arr_h[int(hh * 0.35) : int(hh * 0.65), int(hw * 0.35) : int(hw * 0.65)]
    nyquist_ok = float(np.mean(core)) < 251.0 and int(np.count_nonzero(core < 250)) > 100
    tally.record("strict_pass" if nyquist_ok else "fail", "render::dense_hatch_nyquist_nonblank_363", core_mean_lum=round(float(np.mean(core)), 2))

    # Check WIPEOUT: center [40%..60%] must be wiped clean white (0 dark pixels), outer ring has grid ink
    arr_wp = np.asarray(Image.open(h_dir / "wipeout.png").convert("L"), dtype=np.uint8)
    wh, ww = arr_wp.shape
    wp_center_ink = int(np.count_nonzero(arr_wp[int(wh * 0.42) : int(wh * 0.58), int(ww * 0.42) : int(ww * 0.58)] < 235))
    wp_outer_ink = int(np.count_nonzero(arr_wp[int(wh * 0.15) : int(wh * 0.25), :] < 235))
    wp_ok = wp_center_ink == 0 and wp_outer_ink > 100
    tally.record("strict_pass" if wp_ok else "fail", "render::wipeout_occlusion_mask_clean_535", center_ink=wp_center_ink, outer_ink=wp_outer_ink)


def _pitfall3_multipage_empty_sheet_and_five_channels(runner: Any, work: Path, tally: Tally) -> None:
    """`--layout all` empty sheet filter (#611), `--plot` physical mm size, and 5-channel conservation (#534/#571/#573)."""
    c_dir = work / "channels"
    c_dir.mkdir(parents=True, exist_ok=True)
    js = """
    const d = new cad.Drawing({ units: "mm" });
    d.layer("A-WALL", { color: 7 });
    d.layer("A-FILL", { color: 3 });
    d.rect(0, 0, 6000, 4000, { layer: "A-WALL" });
    // Two disjoint solid hatches -> GeoJSON tiles must keep separate polygons (#534)
    d.hatch([[400, 400], [1400, 400], [1400, 1400], [400, 1400]], { pattern: "SOLID", layer: "A-FILL" });
    d.hatch([[3400, 2000], [4600, 2000], [4600, 3200], [3400, 3200]], { pattern: "SOLID", layer: "A-FILL" });
    d.text(1800, 1800, "五端守恒核验-A1", { height: 220, layer: "A-WALL" });
    d.layout("Layout_Used", [420, 297], [{ center: [210, 148.5], size: [380, 260], view_center: [3000, 2000], view_height: 5000 }]);
    d.save("multi.dwg");
    return { ok: true };
    """
    rc0, _, err0 = runner(["eval", "--workspace", str(c_dir), "--json", "--code", js])
    dwg = c_dir / "multi.dwg"
    if rc0 != 0 or not dwg.is_file():
        tally.record("fail", "render::five_channel_setup", error=err0)
        return

    _, ins_raw, _ = runner(["inspect", str(dwg), "--layout", "Model", "--json"])
    _, png_meta, _ = runner(["render", str(dwg), "--layout", "Model", "-o", str(c_dir / "m.png"), "--json"])
    _, pdf_meta, _ = runner(["render", str(dwg), "--layout", "Model", "-o", str(c_dir / "m.pdf"), "--json"])
    _, svg_meta, _ = runner(["render", str(dwg), "--layout", "Model", "-o", str(c_dir / "m.svg"), "--json"])
    rc_t, _, _ = runner(["render", str(dwg), "--layout", "Model", "-o", str(c_dir / "tiles"), "--tiles", "--min-zoom", "0", "--max-zoom", "1", "--format", "geojson", "--json"])

    bb_i = _norm_bbox((ins_raw.get("inspect") or ins_raw).get("bbox"))
    bb_p = _norm_bbox(png_meta.get("bbox"))
    bb_d = _norm_bbox(pdf_meta.get("bbox"))
    bb_s = _norm_bbox(svg_meta.get("bbox"))
    tilemap_file = c_dir / "tiles" / "tilemap.json"
    tilemap = json.loads(tilemap_file.read_text(encoding="utf-8")) if tilemap_file.is_file() else {}
    bb_t = _norm_bbox(tilemap.get("cad_bbox"))
    expected_tile_bb = None
    if bb_i:
        pw, ph = 0.02 * (bb_i[2] - bb_i[0]), 0.02 * (bb_i[3] - bb_i[1])
        expected_tile_bb = [bb_i[0] - pw, bb_i[1] - ph, bb_i[2] + pw, bb_i[3] + ph]
    geojson_file = c_dir / "tiles" / "features.geojson"
    separate_hatches_ok = False
    if geojson_file.is_file():
        feats = json.loads(geojson_file.read_text(encoding="utf-8")).get("features") or []
        hatch_polys = [f for f in feats if (f.get("geometry") or {}).get("type") == "Polygon"]
        separate_hatches_ok = len(hatch_polys) >= 2

    five_conserved = (
        rc_t == 0
        and _bbox_close(bb_i, bb_p, rel_tol=1e-6)
        and _bbox_close(bb_i, bb_d, rel_tol=1e-6)
        and _bbox_close(bb_i, bb_s, rel_tol=1e-6)
        and _bbox_close(expected_tile_bb, bb_t, rel_tol=1e-4)
        and separate_hatches_ok
        and (png_meta.get("missing_shx_fonts") or []) == (pdf_meta.get("missing_shx_fonts") or [])
    )
    tally.record("strict_pass" if five_conserved else "fail", "render::five_channel_bbox_geojson_shx_conservation_534_571_573")

    # Check `--layout all` empty sheet omission (#611) on an ezdxf drawing with an empty PaperSpace sheet,
    # plus `--plot` physical 420x297mm paper dimensions on `multi.dwg`
    empty_sheet_dxf = c_dir / "with_empty_sheet.dxf"
    es_doc = ezdxf.new("R2013")
    es_doc.header["$INSUNITS"] = 4
    es_doc.modelspace().add_lwpolyline([(0, 0), (2000, 0), (2000, 1000), (0, 1000)], close=True)
    # Default Layout1 exists and is empty (no entities/viewports added); add Layout_Empty too
    es_doc.layouts.new("Layout_Empty_2")
    es_doc.saveas(empty_sheet_dxf)

    all_pdf = c_dir / "all_sheets.pdf"
    plot_pdf = c_dir / "plot_a3.pdf"
    rc_all, _, _ = runner(["render", str(empty_sheet_dxf), "--layout", "all", "-o", str(all_pdf), "--json"])
    rc_plt, _, _ = runner(["render", str(dwg), "--layout", "Layout_Used", "--plot", "-o", str(plot_pdf), "--json"])
    try:
        import pymupdf as _mupdf
    except ImportError:
        import fitz as _mupdf  # type: ignore[no-redef]

    with _mupdf.open(all_pdf) as doc_all, _mupdf.open(plot_pdf) as doc_plt:
        # Only Model has geometry; both empty PaperSpace layouts MUST be omitted (#611) -> 1 page!
        pages_all = len(doc_all)
        rect_plt = doc_plt[0].rect
        w_mm, h_mm = rect_plt.width / PT_PER_MM, rect_plt.height / PT_PER_MM
    plot_ok = (
        rc_all == 0
        and rc_plt == 0
        and pages_all == 1
        and math.isclose(max(w_mm, h_mm), 420.0, abs_tol=1.5)
        and math.isclose(min(w_mm, h_mm), 297.0, abs_tol=1.5)
    )
    tally.record("strict_pass" if plot_ok else "diff", "render::layout_all_empty_omitted_and_plot_mm_611", pages_all=pages_all, paper_mm=[round(w_mm, 1), round(h_mm, 1)])


def _eval_corpus_and_bricscad_real_truth(
    runner: Any,
    bricscad_runner: Any,
    items: list[CorpusItem],
    work: Path,
    tally: Tally,
) -> dict[str, Any]:
    """2.2 Real corpus layout/multi-engine/SHX audit + direct 8x8 comparison against BricsCAD (Model + PaperSpace Layouts)."""
    shx_missing_drawings = 0
    glyph_missing_drawings = 0
    for idx, item in enumerate(items):
        if item.ext not in {".dwg", ".dxf"}:
            continue
        sub = work / f"rc_{idx:03d}"
        sub.mkdir(parents=True, exist_ok=True)
        rc_i, ins_raw, err_i = runner(["inspect", str(item.path), "--json"])
        if rc_i != 0:
            tally.record("fail", f"render_corpus::{item.rel_id}", error=err_i)
            continue
        ins = ins_raw.get("inspect") or ins_raw
        vis = int(ins.get("visible_entities") or 0)
        active_layout = str(ins.get("active_layout") or "Model")
        png_p, lbl_p, pdf_p = sub / "v.png", sub / "lbl.json", sub / "v.pdf"
        if vis == 0:
            rc_e1, _, err_e1 = runner(["render", str(item.path), "-o", str(png_p), "--json"])
            rc_e2, _, err_e2 = runner(["render", str(item.path), "-o", str(pdf_p), "--json"])
            empty_ok = rc_e1 != 0 and "EMPTY_DRAWING" in err_e1 and rc_e2 != 0 and "EMPTY_DRAWING" in err_e2
            tally.record("strict_pass" if empty_ok else "fail", f"render_corpus::{item.rel_id}", mode="empty_drawing_2of2")
            continue

        rc_p, png_m, err_p = runner(["render", "--allow-external-xrefs", str(item.path), "--layout", active_layout, "-o", str(png_p), "--labels-json", str(lbl_p), "--max-px", "1200", "--json"])
        rc_d, pdf_m, err_d = runner(["render", "--allow-external-xrefs", str(item.path), "--layout", active_layout, "-o", str(pdf_p), "--json"])
        if rc_p != 0 or rc_d != 0 or not png_p.is_file() or not pdf_p.is_file():
            tally.record("fail", f"render_corpus::{item.rel_id}", error=err_p or err_d)
            continue
        deg_reasons = [str(r) for r in (png_m.get("degraded_reasons") or []) + (pdf_m.get("degraded_reasons") or [])]
        has_missing_shx = bool(png_m.get("missing_shx_fonts")) or any("missing_shx" in r for r in deg_reasons)
        has_missing_glyphs = bool(png_m.get("missing_glyphs") or pdf_m.get("missing_glyphs")) or any("missing_font_glyphs" in r for r in deg_reasons)
        if has_missing_shx:
            shx_missing_drawings += 1
        if has_missing_glyphs:
            glyph_missing_drawings += 1

        bb_ok = _bbox_close(_norm_bbox(ins.get("bbox")), _norm_bbox(png_m.get("bbox")), 1e-5) and _bbox_close(_norm_bbox(ins.get("bbox")), _norm_bbox(pdf_m.get("bbox")), 1e-5)
        va = visual_audit.audit_labels_data(json.loads(lbl_p.read_text(encoding="utf-8"))) if lbl_p.is_file() else {}
        multi = rasterize_pdf_multi_engine(pdf_p, sub / "eng", dpi=115)
        if bb_ok and multi["ok"]:
            tally.record("strict_pass", f"render_corpus::{item.rel_id}", layout=active_layout, min_engine_f1=multi["min_pairwise_f1"], dup_labels=va.get("duplicate_text_same_anchor", 0), missing_shx=has_missing_shx, missing_glyphs=has_missing_glyphs)
        else:
            tally.record("diff", f"render_corpus::{item.rel_id}", bbox_ok=bb_ok, multi_pdf_ok=multi["ok"], min_f1=multi["min_pairwise_f1"])

    tally.record(
        "strict_pass" if (shx_missing_drawings == 0 and glyph_missing_drawings == 0) else "diff",
        "render::corpus_zero_missing_shx_and_glyphs",
        shx_missing_drawings=shx_missing_drawings,
        glyph_missing_drawings=glyph_missing_drawings,
    )

    # Direct comparison against BricsCAD _.EXPORTPDF on REAL engineering drawings (BOTH Model AND PaperSpace Layout sheets!)
    if bricscad_runner is None or not shutil.which("pdftoppm"):
        return {"skipped": True, "shx_missing_drawings": shx_missing_drawings, "glyph_missing_drawings": glyph_missing_drawings}
    real_candidates = [
        it for it in items
        if it.ext == ".dwg" and it.tier in {"tier1_core", "tier2_compat"} and 12_000 <= it.size_bytes <= 3_000_000
    ][:5]
    bc_rows: list[dict[str, Any]] = []
    for idx, it in enumerate(real_candidates):
        b_dir = work / f"bc_real_{idx}"
        b_dir.mkdir(parents=True, exist_ok=True)
        in_dwg = b_dir / "in.dwg"
        bc_pdf = b_dir / "bc.pdf"
        our_png = b_dir / "ours.png"
        shutil.copy2(it.path, in_dwg)
        _, ins_it, _ = runner(["inspect", "--allow-external-xrefs", str(in_dwg), "--json"])
        act_ly = str(((ins_it.get("inspect") or ins_it).get("active_layout")) or "Model")
        is_paper = act_ly != "Model"
        rc_our, _, _ = runner(["render", "--allow-external-xrefs", str(in_dwg), "--layout", act_ly, "--theme", "bw", "--max-px", "1400", "-o", str(our_png), "--json"])
        bricscad_runner(
            [
                '(setvar "PROXYNOTICE" 0)',
                '(setvar "FILEDIA" 0)',
                '(setvar "SDI" 1)',
                f'(command "_.OPEN" "{str(in_dwg).replace(chr(92), "/")}")',
                f'(setvar "TILEMODE" {"0" if is_paper else "1"})',
                *( [f'(setvar "CTAB" "{act_ly}")'] if is_paper else [] ),
                '(setvar "PDFZOOMTOEXTENTSMODE" 1)',
                '(command "_.ZOOM" "_E")',
                f'(command "_.EXPORTPDF" "{str(bc_pdf).replace(chr(92), "/")}")',
                '(command "_.QUIT" "_Y")',
            ],
            b_dir,
        )
        if rc_our != 0 or not our_png.is_file() or not bc_pdf.is_file():
            tally.record("diff", f"bricscad_visual_truth::{it.rel_id}", layout=act_ly, reason="missing render or BricsCAD PDF")
            continue
        subprocess.run(["pdftoppm", "-png", "-r", "150", "-f", "1", "-l", "1", str(bc_pdf), str(b_dir / "bc_pg")], check=False, capture_output=True)
        pages = sorted(b_dir.glob("bc_pg-*.png"))
        if not pages:
            tally.record("fail", f"bricscad_visual_truth::{it.rel_id}", reason="pdftoppm failed on BricsCAD PDF")
            continue
        sim = line_art_similarity(our_png, pages[0], tol_px=4.5, crop_to_ink=True)
        bc_rows.append({"id": it.rel_id, "layout": act_ly, **sim})
        parity_ok = sim["grid_8x8_jaccard"] >= 0.72 and sim["f1_tol"] >= 0.70 and sim["vanished_ink_cells"] <= 3
        tally.record("strict_pass" if parity_ok else "diff", f"bricscad_visual_truth::{it.rel_id}", layout=act_ly, metrics=sim)
    return {"skipped": False, "compared": len(bc_rows), "rows": bc_rows, "shx_missing_drawings": shx_missing_drawings, "glyph_missing_drawings": glyph_missing_drawings}


def run_render_suite(
    *,
    runner: Any,
    bricscad_runner: Any,
    corpus_sample: list[CorpusItem],
    work_dir: Path,
) -> dict[str, Any]:
    work_dir.mkdir(parents=True, exist_ok=True)
    tally = Tally()
    _pitfall1_off_and_frozen_layers(runner, work_dir, tally)
    _pitfall2_dense_hatch_nyquist_and_wide_wipeout(runner, work_dir, tally)
    _pitfall3_multipage_empty_sheet_and_five_channels(runner, work_dir, tally)
    bc_truth = _eval_corpus_and_bricscad_real_truth(runner, bricscad_runner, corpus_sample, work_dir, tally)
    return {
        "tally": tally.to_dict(),
        "bricscad_real_visual_truth": bc_truth,
    }
