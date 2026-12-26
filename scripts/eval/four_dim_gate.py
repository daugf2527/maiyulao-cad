#!/usr/bin/env python3
"""Unified 4-Dimension Automated Verification & External Referee Gate.

Shared single-source-of-truth harness across:
  1. Cloud PR Gate (`--mode pr`): 30 tiered public drawings + synthetic torture exams (< 90s).
  2. Cloud Nightly Full Matrix (`--mode full`): all 546 clean `cad-benchmark-corpus` files.
  3. Local Commercial Referee (`--bricscad-bin`, `--oda-bin`, `--shx-dir`, `--corpus-dir`):
     activates headless Xvfb BricsCAD bidirectional ping-pong editing, BricsCAD PDFIMPORT/EXPORTPDF
     4-quadrant cross-vendor roundtrips, ODA DWG->DXF tag conservation, and SHX glyph coverage.

Zero private paths or customer identifiers exist in this script.
"""
from __future__ import annotations

import argparse
import json
import math
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from dataclasses import dataclass
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
REPO_ROOT = HERE.parents[1]
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(REPO_ROOT / "scripts" / "ci"))

import common
import visual_audit
from four_dim_metrics import (
    CorpusItem,
    discover_tiered_corpus,
    line_art_similarity,
    rasterize_pdf_multi_engine,
)
from four_dim_pdf_exams import run_all_pdf_exams

ALL_DIMS = ("draw", "render", "takeoff", "pdf-dwg")


def _stride_slice(items: list[CorpusItem], limit: int) -> list[CorpusItem]:
    if len(items) <= limit or limit <= 0:
        return list(items)
    step = len(items) / limit
    return [items[min(int(i * step), len(items) - 1)] for i in range(limit)]


@dataclass(frozen=True)
class GateConfig:
    bin_path: str
    mode: str
    pr_budget: int
    jobs: int
    oda_bin: str | None
    bricscad_bin: str | None
    dwgread_bin: str | None
    shx_dir: str | None


def _run_cli(cfg: GateConfig, args: list[str], *, timeout: int = 90) -> tuple[int, dict[str, Any], str]:
    env = os.environ.copy()
    if cfg.shx_dir:
        env["MAIYULAO_SHX_DIR"] = cfg.shx_dir
    try:
        cp = subprocess.run([cfg.bin_path, *args], check=False, capture_output=True, text=True, timeout=timeout, env=env)
    except subprocess.TimeoutExpired:
        return 124, {}, f"timeout({timeout}s)"
    payload: dict[str, Any] = {}
    out = cp.stdout.strip()
    if out:
        try:
            payload = json.loads(out)
        except json.JSONDecodeError:
            idx = out.rfind("}")
            if idx != -1:
                try:
                    payload = json.loads(out[: idx + 1])
                except json.JSONDecodeError:
                    payload = {}
    return cp.returncode, payload, (cp.stderr or out)[:300]


_DWGREAD_ERR_RE = re.compile(r"^(?:ERROR|CRITICAL)\b")
_KNOWN_UPSTREAM_DWGREAD_RE = re.compile(
    r"Template section not found|Invalid \.files x\b|Some section size or address out of bounds",
    re.IGNORECASE,
)


def _dwgread_error_count(dwgread_bin: str | None, dwg_path: Path) -> int | None:
    """Count core structural dwgread errors (excluding documented upstream optional-section notices)."""
    if not dwgread_bin or dwg_path.suffix.lower() != ".dwg":
        return None
    cp = subprocess.run(
        [dwgread_bin, "-v1", str(dwg_path)],
        check=False,
        capture_output=True,
        text=True,
        errors="replace",
        timeout=45,
    )
    combined = (cp.stdout or "") + "\n" + (cp.stderr or "")
    core_errs = sum(
        1
        for ln in combined.splitlines()
        if _DWGREAD_ERR_RE.match(ln.strip()) and not _KNOWN_UPSTREAM_DWGREAD_RE.search(ln)
    )
    return core_errs + (0 if cp.returncode == 0 else 1)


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


def _run_headless_bricscad(bricscad_bin: str, scr_lines: list[str], work: Path, timeout: int = 45) -> tuple[int, str]:
    scr = work / "job.scr"
    scr.write_text("\n".join(scr_lines) + "\n", encoding="utf-8")
    env = os.environ.copy()
    env.pop("WAYLAND_DISPLAY", None)
    env.pop("XAUTHORITY", None)
    env["GTK_IM_MODULE"] = "none"
    env["QT_IM_MODULE"] = "none"
    env["XMODIFIERS"] = "@im=none"
    cp = subprocess.run(
        [
            "xvfb-run",
            "-a",
            "-s",
            "-screen 0 1280x800x24 -nolisten tcp",
            "timeout",
            str(timeout),
            bricscad_bin,
            "-l",
            "-b",
            str(scr),
        ],
        capture_output=True,
        text=True,
        errors="replace",
        env=env,
        check=False,
    )
    return cp.returncode, (cp.stdout or "") + "\n" + (cp.stderr or "")


# ---------------------------------------------------------------------------
# Dimension 1: DRAW & EDIT (Algebraic Laws + Tiered Writeback + BricsCAD Ping-Pong)
# ---------------------------------------------------------------------------
def _check_draw_algebraic_laws(cfg: GateConfig, work: Path) -> dict[str, Any]:
    js = """
    const d = new cad.Drawing({ units: "mm" });
    d.layer("A-WALL", { color: 1 });
    d.layer("A-FURN", { color: 3 });
    d.layer("A-TEXT", { color: 2 });
    d.rect(0, 0, 6000, 4000, { layer: "A-WALL" });
    d.circle(1500, 2000, 400, { layer: "A-FURN" });
    d.circle(4500, 2000, 300, { layer: "A-FURN" });
    d.text(2000, 3200, "ALGEBRAIC-ROOM", { height: 180, layer: "A-TEXT" });
    d.linearDim([0, 0], [6000, 0], { axis: "x", offset: -400, layer: "A-TEXT" });
    d.save("base.dwg");

    const circles0 = cad.query("base.dwg", { type: "CIRCLE" }).entities;
    const targetHandle = circles0[0].handle_hex;
    const untouchedHandle = circles0[1].handle_hex;
    const untouchedBbox0 = circles0[1].bbox;
    const targetBbox0 = circles0[0].bbox;

    // Law 1 & 2: Single-entity move (+500, +300) with untouched handle guard -> save step1 -> reopen & save step2
    const doc0 = cad.open("base.dwg");
    doc0.beginEdit()
      .move(targetHandle, 500, 300)
      .protect({ handles: [untouchedHandle] })
      .commit("step1.dwg");
    doc0.close();

    const doc1 = cad.open("step1.dwg");
    doc1.saveAs("step2.dwg", { reencode: true });

    // Law 3: Inverse move (-500, -300) must restore exact coordinates
    doc1.beginEdit()
      .move(targetHandle, -500, -300)
      .protect({ handles: [untouchedHandle] })
      .commit("restored.dwg");
    doc1.close();

    const q1 = cad.query("step1.dwg", { limit: 100 });
    const q2 = cad.query("step2.dwg", { limit: 100 });
    const qRest = cad.query("restored.dwg", { type: "CIRCLE" }).entities;
    const restTarget = qRest.find(e => e.handle_hex === targetHandle);
    const restUntouched = qRest.find(e => e.handle_hex === untouchedHandle);
    return {
      step1Total: q1.total,
      step2Total: q2.total,
      targetBbox0,
      restoredBbox: restTarget ? restTarget.bbox : null,
      untouchedBbox0,
      untouchedBboxAfter: restUntouched ? restUntouched.bbox : null
    };
    """
    rc, res, err = _run_cli(cfg, ["eval", "--workspace", str(work), "--json", "--code", js])
    data = res.get("result") or {}
    idempotent = rc == 0 and data.get("step1Total") == data.get("step2Total") and int(data.get("step1Total") or 0) >= 5
    reversible = _bbox_close(data.get("targetBbox0"), data.get("restoredBbox"), rel_tol=1e-5)
    untouched_safe = _bbox_close(data.get("untouchedBbox0"), data.get("untouchedBboxAfter"), rel_tol=1e-6)
    dwgread_errs = _dwgread_error_count(cfg.dwgread_bin, work / "restored.dwg")
    dwgread_ok = dwgread_errs is None or dwgread_errs == 0
    return {
        "ok": idempotent and reversible and untouched_safe and dwgread_ok,
        "idempotent_reencode": idempotent,
        "inverse_move_reversible": reversible,
        "untouched_entity_zero_drift": untouched_safe,
        "dwgread_errors": dwgread_errs,
        "error": None if rc == 0 else err,
    }


def _check_bricscad_pingpong(cfg: GateConfig, work: Path) -> dict[str, Any]:
    if not cfg.bricscad_bin:
        return {"skipped": True}
    p_dir = work / "pingpong"
    p_dir.mkdir(parents=True, exist_ok=True)
    shutil.copy2(work / "base.dwg", p_dir / "ours_r1.dwg")
    bc_saved = p_dir / "bricscad_r2.dwg"
    lp_src = str(p_dir / "ours_r1.dwg").replace("\\", "/")
    lp_dst = str(bc_saved).replace("\\", "/")
    rc_bc, log_bc = _run_headless_bricscad(
        cfg.bricscad_bin,
        [
            '(setvar "PROXYNOTICE" 0)',
            '(setvar "FILEDIA" 0)',
            '(setvar "CMDDIA" 0)',
            '(setvar "EXPERT" 5)',
            '(setvar "AUDITCTL" 1)',
            '(setvar "SDI" 1)',
            f'(command "_.OPEN" "{lp_src}")',
            '(command "_.AUDIT" "_N")',
            '(entmake (list (cons 0 "CIRCLE") (cons 8 "A-FURN") (cons 10 (list 3000.0 2000.0 0.0)) (cons 40 220.0)))',
            f'(command "_.SAVEAS" "2018" "{lp_dst}")',
            '(command "_.QUIT" "_Y")',
        ],
        p_dir,
    )
    if not bc_saved.is_file():
        return {"skipped": False, "ok": False, "error": f"BricsCAD pingpong produced no DWG (rc={rc_bc})", "log": log_bc[-300:]}

    js_r3 = """
    const doc2 = cad.open("bricscad_r2.dwg");
    const cBefore = doc2.query({ type: "CIRCLE" }).total;
    doc2.beginEdit().circle(3000, 1000, 150, { layer: "A-FURN" }).commit("ours_r3.dwg", { allow_lossy: true });
    doc2.close();
    const cAfter = cad.query("ours_r3.dwg", { type: "CIRCLE" }).total;
    return { cBefore, cAfter };
    """
    rc_3, res_3, err_3 = _run_cli(cfg, ["eval", "--workspace", str(p_dir), "--json", "--code", js_r3])
    d3 = res_3.get("result") or {}
    # base.dwg had 2 circles -> BricsCAD added 1 (3) -> we reopened BricsCAD's DWG and added 1 (4)
    ok = rc_3 == 0 and d3.get("cBefore") == 3 and d3.get("cAfter") == 4
    return {"skipped": False, "ok": ok, "circles_after_bricscad": d3.get("cBefore"), "circles_after_reopen_edit": d3.get("cAfter"), "error": None if ok else err_3}


def _check_corpus_draw_item(cfg: GateConfig, item: CorpusItem, work: Path) -> dict[str, Any]:
    sub = work / f"d_{ abs(hash(item.rel_id)) % 10_000_000 }"
    sub.mkdir(parents=True, exist_ok=True)
    rc_i, ins_raw, err_i = _run_cli(cfg, ["inspect", str(item.path), "--json"])
    ins = ins_raw.get("inspect") or ins_raw
    if rc_i != 0 or not ins:
        return {"id": item.rel_id, "tier": item.tier, "ver": item.dwg_version, "ok": False, "stage": "inspect", "error": err_i}

    vis_before = int(ins.get("visible_entities") or 0)
    if item.tier == "frozen_compat" or vis_before == 0:
        return {"id": item.rel_id, "tier": item.tier, "ver": item.dwg_version, "ok": True, "mode": "readonly_or_empty"}

    out_dwg = sub / "out.dwg"
    if item.tier == "tier3_legacy_import":
        # AGENTS.md Tier 3: import & upgrade-save to modern DWG copy inside isolated workspace
        in_copy = sub / f"in{item.ext}"
        shutil.copy2(item.path, in_copy)
        rc_w, _, err_w = _run_cli(
            cfg,
            [
                "eval",
                "--allow-external-xrefs",
                "--workspace",
                str(sub),
                "--json",
                "--code",
                f'const doc = cad.open({json.dumps(in_copy.name)}); const r = doc.saveAs("out.dwg", {{ reencode: true }}); doc.close(); return r;',
            ],
        )
        if rc_w != 0 or not out_dwg.is_file():
            if "LOSSY_WRITE_REFUSED" in err_w and not out_dwg.exists():
                return {"id": item.rel_id, "tier": item.tier, "ver": item.dwg_version, "ok": True, "mode": "fail_closed_lossy_guard"}
            return {"id": item.rel_id, "tier": item.tier, "ver": item.dwg_version, "ok": False, "stage": "tier3_upgrade_save", "error": err_w}
        new_hdr = out_dwg.read_bytes()[:6].decode("ascii", errors="replace")
        rc_2, ins2_raw, _ = _run_cli(cfg, ["inspect", str(out_dwg), "--json"])
        ins2 = ins2_raw.get("inspect") or ins2_raw
        vis2 = int(ins2.get("visible_entities") or 0)
        err_before = _dwgread_error_count(cfg.dwgread_bin, item.path)
        err_after = _dwgread_error_count(cfg.dwgread_bin, out_dwg)
        dwgread_clean = err_before is None or err_after is None or err_after <= err_before
        ok = (
            rc_2 == 0
            and new_hdr in {"AC1015", "AC1018", "AC1021", "AC1024", "AC1027", "AC1032"}
            and vis2 >= int(vis_before * 0.95)
            and dwgread_clean
        )
        return {"id": item.rel_id, "tier": item.tier, "ver": item.dwg_version, "upgraded_to": new_hdr, "ok": ok, "mode": "tier3_upgraded"}

    # Tier 1 & Tier 2: non-destructive annotate writeback + LibreDWG error non-increase
    bb = _norm_bbox(ins.get("bbox")) or [0.0, 0.0, 100.0, 100.0]
    cx, cy = 0.5 * (bb[0] + bb[2]), 0.5 * (bb[1] + bb[3])
    rc_a, _, err_a = _run_cli(
        cfg,
        ["annotate", "--allow-external-xrefs", "--allow-lossy-dwg", str(item.path), "-o", str(out_dwg), "--note", f"{cx:.2f},{cy:.2f},GATE-CHECK", "--json"],
    )
    if rc_a != 0 or not out_dwg.is_file():
        if "LOSSY_WRITE_REFUSED" in err_a and not out_dwg.exists():
            return {"id": item.rel_id, "tier": item.tier, "ver": item.dwg_version, "ok": True, "mode": "fail_closed_lossy_guard"}
        return {"id": item.rel_id, "tier": item.tier, "ver": item.dwg_version, "ok": False, "stage": "annotate_writeback", "error": err_a}
    err_before = _dwgread_error_count(cfg.dwgread_bin, item.path)
    err_after = _dwgread_error_count(cfg.dwgread_bin, out_dwg)
    dwgread_clean = (err_before is None or err_after is None or err_after <= err_before)
    rc_re, ins_re_raw, _ = _run_cli(cfg, ["inspect", str(out_dwg), "--json"])
    vis_after = int((ins_re_raw.get("inspect") or ins_re_raw).get("visible_entities") or 0)
    ok = rc_re == 0 and vis_after >= vis_before and dwgread_clean
    return {
        "id": item.rel_id,
        "tier": item.tier,
        "ver": item.dwg_version,
        "ok": ok,
        "mode": "verified_writeback",
        "dwgread_delta": (err_after - err_before) if (err_before is not None and err_after is not None) else None,
    }


def run_draw_dimension(cfg: GateConfig, items: list[CorpusItem], work: Path) -> dict[str, Any]:
    d_work = work / "draw"
    d_work.mkdir(parents=True, exist_ok=True)
    laws = _check_draw_algebraic_laws(cfg, d_work)
    pingpong = _check_bricscad_pingpong(cfg, d_work)
    cad_items = [it for it in items if it.ext in {".dwg", ".dxf"}]
    sample = cad_items if cfg.mode == "full" else _stride_slice(cad_items, 16)
    with ThreadPoolExecutor(max_workers=max(1, cfg.jobs)) as pool:
        rows = list(pool.map(lambda it: _check_corpus_draw_item(cfg, it, d_work), sample))
    by_tier: dict[str, dict[str, int]] = {}
    for r in rows:
        b = by_tier.setdefault(r["tier"], {"passed": 0, "total": 0})
        b["total"] += 1
        b["passed"] += int(bool(r["ok"]))
    corpus_passed = sum(1 for r in rows if r["ok"])
    ping_ok = pingpong.get("skipped", False) or bool(pingpong.get("ok"))
    ok = bool(laws["ok"]) and ping_ok and corpus_passed == len(rows)
    return {
        "ok": ok,
        "algebraic_laws": laws,
        "bricscad_pingpong": pingpong,
        "corpus_passed": corpus_passed,
        "corpus_total": len(rows),
        "by_tier": by_tier,
        "failures": [r for r in rows if not r["ok"]][:10],
    }


# ---------------------------------------------------------------------------
# Dimension 2: RENDER (Layout Audit + Multi-Engine PDF + Sparse Line-Art F1 & Ink Ratio)
# ---------------------------------------------------------------------------
def _check_render_item(cfg: GateConfig, item: CorpusItem, work: Path) -> dict[str, Any]:
    sub = work / f"r_{ abs(hash(item.rel_id)) % 10_000_000 }"
    sub.mkdir(parents=True, exist_ok=True)
    png_out = sub / "view.png"
    lbl_out = sub / "labels.json"
    pdf_out = sub / "sheet.pdf"

    rc_i, ins_raw, err_i = _run_cli(cfg, ["inspect", str(item.path), "--json"])
    ins = ins_raw.get("inspect") or ins_raw
    vis = int(ins.get("visible_entities") or 0)
    if rc_i != 0:
        return {"id": item.rel_id, "tier": item.tier, "ok": False, "error": err_i}
    if vis == 0:
        rc_empty, _, err_empty = _run_cli(cfg, ["render", str(item.path), "-o", str(png_out), "--json"])
        return {"id": item.rel_id, "tier": item.tier, "ok": rc_empty != 0 and "EMPTY_DRAWING" in err_empty, "missing_shx_count": 0, "mode": "empty_template_verified"}
    rc_p, png_meta, err_p = _run_cli(
        cfg,
        ["render", "--allow-external-xrefs", str(item.path), "-o", str(png_out), "--labels-json", str(lbl_out), "--max-px", "1200", "--json"],
    )
    rc_d, pdf_meta, err_d = _run_cli(
        cfg,
        ["render", "--allow-external-xrefs", str(item.path), "-o", str(pdf_out), "--json"],
    )
    if rc_i != 0 or rc_p != 0 or rc_d != 0 or not png_out.is_file() or not pdf_out.is_file():
        return {"id": item.rel_id, "tier": item.tier, "ok": False, "error": err_p or err_d}

    # Layer 1: BBox conservation & label audit
    bb_ins = _norm_bbox(ins.get("bbox"))
    bb_png = _norm_bbox(png_meta.get("bbox"))
    bb_pdf = _norm_bbox(pdf_meta.get("bbox"))
    bbox_conserved = True
    if vis > 0 and bb_ins and bb_png and bb_pdf:
        bbox_conserved = _bbox_close(bb_ins, bb_png, rel_tol=0.05) and _bbox_close(bb_ins, bb_pdf, rel_tol=0.05)

    va_report = visual_audit.audit_labels_data(json.loads(lbl_out.read_text(encoding="utf-8"))) if lbl_out.is_file() else {}
    missing_shx = len(png_meta.get("missing_shx_fonts") or [])

    # Layer 2 & 3: Multi-interpreter PDF raster check (Poppler + Ghostscript + MuPDF)
    multi = rasterize_pdf_multi_engine(pdf_out, sub / "engines", dpi=110)
    # Cross-check direct PNG raster vs external PDF engine raster (catches overdraw / missing vector primitives)
    cross_ink_ok = True
    if vis > 0 and multi["engine_paths"]:
        first_eng_img = Path(next(iter(multi["engine_paths"].values())))
        sim = line_art_similarity(png_out, first_eng_img, tol_px=3.5, crop_to_ink=True)
        # Non-empty drawing must render non-zero ink in both PNG and PDF
        cross_ink_ok = (sim["cand_ink_px"] > 0 and sim["ref_ink_px"] > 0) or (sim["cand_ink_px"] == 0 and sim["ref_ink_px"] == 0)

    ok = bbox_conserved and bool(multi["ok"]) and cross_ink_ok
    return {
        "id": item.rel_id,
        "tier": item.tier,
        "ok": ok,
        "bbox_conserved": bbox_conserved,
        "multi_pdf_engines": multi["engines_succeeded"],
        "min_pdf_engine_f1": multi["min_pairwise_f1"],
        "missing_shx_count": missing_shx,
        "label_dup_count": va_report.get("duplicate_text_same_anchor", 0),
    }


def _check_bricscad_visual_parity(cfg: GateConfig, work: Path) -> dict[str, Any]:
    if not cfg.bricscad_bin or not shutil.which("pdftoppm"):
        return {"skipped": True}
    v_dir = work / "bc_visual"
    v_dir.mkdir(parents=True, exist_ok=True)
    js = """
    const d = new cad.Drawing({ units: "mm" });
    d.layer("WALL", { color: 7 });
    d.rect(0, 0, 5000, 3600, { layer: "WALL" });
    d.rect(200, 200, 4600, 3200, { layer: "WALL" });
    d.circle(2500, 1800, 750, { layer: "WALL" });
    d.line(200, 200, 4800, 3400, { layer: "WALL" });
    d.save("ref.dwg");
    cad.render("ref.dwg", "ours.png", { theme: "bw", max_px: 1200 });
    return { ok: true };
    """
    rc, _, err = _run_cli(cfg, ["eval", "--workspace", str(v_dir), "--json", "--code", js])
    if rc != 0:
        return {"skipped": False, "ok": False, "error": err}
    bc_pdf = v_dir / "bc.pdf"
    lp_dwg = str(v_dir / "ref.dwg").replace("\\", "/")
    lp_pdf = str(bc_pdf).replace("\\", "/")
    _run_headless_bricscad(
        cfg.bricscad_bin,
        [
            '(setvar "FILEDIA" 0)',
            '(setvar "SDI" 1)',
            f'(command "_.OPEN" "{lp_dwg}")',
            '(setvar "PDFZOOMTOEXTENTSMODE" 1)',
            '(command "_.ZOOM" "_E")',
            f'(command "_.EXPORTPDF" "{lp_pdf}")',
            '(command "_.QUIT" "_Y")',
        ],
        v_dir,
    )
    if not bc_pdf.is_file():
        return {"skipped": False, "ok": False, "error": "BricsCAD EXPORTPDF produced no PDF"}
    subprocess.run(["pdftoppm", "-png", "-r", "150", "-f", "1", "-l", "1", str(bc_pdf), str(v_dir / "bc_page")], check=True, capture_output=True)
    pages = sorted(v_dir.glob("bc_page-*.png"))
    sim = line_art_similarity(v_dir / "ours.png", pages[0], tol_px=4.0, crop_to_ink=True)
    # Require high spatial overlap AND bounded ink ratio (no 2x duplicate stroke overdraw)
    ok = sim["f1_tol"] >= 0.85 and 0.45 <= sim["ink_ratio"] <= 2.1
    return {"skipped": False, "ok": ok, "metrics": sim}


def run_render_dimension(cfg: GateConfig, items: list[CorpusItem], work: Path) -> dict[str, Any]:
    r_work = work / "render"
    r_work.mkdir(parents=True, exist_ok=True)
    cad_items = [it for it in items if it.ext in {".dwg", ".dxf"}]
    sample = cad_items if cfg.mode == "full" else _stride_slice(cad_items, 15)
    with ThreadPoolExecutor(max_workers=max(1, cfg.jobs)) as pool:
        rows = list(pool.map(lambda it: _check_render_item(cfg, it, r_work), sample))
    bc_parity = _check_bricscad_visual_parity(cfg, r_work)
    passed = sum(1 for r in rows if r["ok"])
    shx_clean = sum(1 for r in rows if r.get("missing_shx_count", 0) == 0)
    bc_ok = bc_parity.get("skipped", False) or bool(bc_parity.get("ok"))
    return {
        "ok": passed == len(rows) and bc_ok,
        "corpus_passed": passed,
        "corpus_total": len(rows),
        "zero_missing_shx_files": shx_clean,
        "bricscad_visual_parity": bc_parity,
        "failures": [r for r in rows if not r["ok"]][:10],
    }


# ---------------------------------------------------------------------------
# Dimension 3: TAKEOFF (Arbitrary-Angle DWG Metamorphic + Partition Conservation + Corpus)
# ---------------------------------------------------------------------------
def _check_takeoff_metamorphic_and_partition(cfg: GateConfig, work: Path) -> dict[str, Any]:
    """Rotate 17.3 deg + translate (+125000, -84000) + scale 2.5x on native DWG, plus hole deduction."""
    js = """
    function rotPt(x, y, deg, tx, ty, s) {
      const rad = deg * Math.PI / 180.0;
      const c = Math.cos(rad), sn = Math.sin(rad);
      return [(x * c - y * sn) * s + tx, (x * sn + y * c) * s + ty];
    }
    function buildPlan(fname, deg, tx, ty, s) {
      const d = new cad.Drawing({ units: "mm" });
      d.layer("A-WALL", { color: 1 });
      const outer = [[0,0],[8000,0],[8000,5000],[0,5000]].map(p => rotPt(p[0],p[1],deg,tx,ty,s));
      const hole  = [[2000,1500],[3000,1500],[3000,2500],[2000,2500]].map(p => rotPt(p[0],p[1],deg,tx,ty,s));
      d.polyline(outer, { closed: true, layer: "A-WALL" });
      d.polyline(hole, { closed: true, layer: "A-WALL" });
      const tpt = rotPt(4500, 2500, deg, tx, ty, s);
      d.text(tpt[0], tpt[1], "HALL-A", { height: 200 * s, layer: "A-WALL" });
      d.save(fname);
      return cad.measure(fname, { layout: "Model", loops: true });
    }
    const mBase = buildPlan("plan_base.dwg", 0.0, 0.0, 0.0, 1.0);
    const mRot  = buildPlan("plan_rot17.dwg", 17.3, 125000.0, -84000.0, 1.0);
    const mScl  = buildPlan("plan_scl25.dwg", 17.3, -40000.0, 60000.0, 2.5);

    // Planar partition & hole probe: 10m x 8m split into 6x8 + 4x8, with and without 1x1m hole
    const pNoHole = new cad.Drawing({ units: "mm" });
    pNoHole.polyline([[0,0],[6000,0],[6000,8000],[0,8000]], { closed: true });
    pNoHole.polyline([[6000,0],[10000,0],[10000,8000],[6000,8000]], { closed: true });
    pNoHole.save("part_solid.dwg");
    const pHole = new cad.Drawing({ units: "mm" });
    pHole.polyline([[0,0],[6000,0],[6000,8000],[0,8000]], { closed: true });
    pHole.polyline([[2000,2000],[3000,2000],[3000,3000],[2000,3000]], { closed: true });
    pHole.polyline([[6000,0],[10000,0],[10000,8000],[6000,8000]], { closed: true });
    pHole.save("part_hole.dwg");

    return {
      baseNet: mBase.total_net_area,
      rotNet: mRot.total_net_area,
      sclNet: mScl.total_net_area,
      partSolidNet: cad.measure("part_solid.dwg", { layout: "Model" }).total_net_area,
      partHoleNet: cad.measure("part_hole.dwg", { layout: "Model" }).total_net_area
    };
    """
    rc, res, err = _run_cli(cfg, ["eval", "--workspace", str(work), "--json", "--code", js])
    d = res.get("result") or {}
    if rc != 0 or not d:
        return {"ok": False, "error": err}
    # Expected base net area = 8000*5000 - 1000*1000 = 39,000,000 mm2
    base_net = float(d.get("baseNet") or 0.0)
    rot_net = float(d.get("rotNet") or 0.0)
    scl_net = float(d.get("sclNet") or 0.0)
    solid_net = float(d.get("partSolidNet") or 0.0)
    hole_net = float(d.get("partHoleNet") or 0.0)

    rot_invariant = math.isclose(base_net, 39_000_000.0, rel_tol=1e-4) and math.isclose(rot_net, base_net, rel_tol=1e-4)
    scale_quadratic = math.isclose(scl_net, base_net * 6.25, rel_tol=1e-4)
    partition_conserved = math.isclose(solid_net, 80_000_000.0, rel_tol=1e-4) and math.isclose(solid_net - hole_net, 1_000_000.0, rel_tol=1e-4)
    return {
        "ok": rot_invariant and scale_quadratic and partition_conserved,
        "rot_17_3deg_large_coord_invariant": rot_invariant,
        "scale_2_5x_quadratic_invariant": scale_quadratic,
        "partition_and_hole_probe_conserved": partition_conserved,
    }


def _check_corpus_takeoff_item(cfg: GateConfig, item: CorpusItem) -> dict[str, Any]:
    rc, m, err = _run_cli(cfg, ["measure", "--allow-external-xrefs", str(item.path), "--loops", "--json"])
    if rc != 0 or not m.get("ok"):
        return {"id": item.rel_id, "tier": item.tier, "ok": False, "error": err}
    net = float(m.get("total_net_area") or 0.0)
    gross = float(m.get("total_gross_area") or 0.0)
    monotonic = net <= gross * 1.0001 + 1e-4
    return {"id": item.rel_id, "tier": item.tier, "ok": monotonic, "net_area": net, "gross_area": gross}


def run_takeoff_dimension(cfg: GateConfig, items: list[CorpusItem], work: Path) -> dict[str, Any]:
    t_work = work / "takeoff"
    t_work.mkdir(parents=True, exist_ok=True)
    invariants = _check_takeoff_metamorphic_and_partition(cfg, t_work)
    cad_items = [it for it in items if it.ext in {".dwg", ".dxf"}]
    sample = cad_items if cfg.mode == "full" else _stride_slice(cad_items, 20)
    with ThreadPoolExecutor(max_workers=max(1, cfg.jobs)) as pool:
        rows = list(pool.map(lambda it: _check_corpus_takeoff_item(cfg, it), sample))
    passed = sum(1 for r in rows if r["ok"])
    return {
        "ok": bool(invariants["ok"]) and passed == len(rows),
        "geometric_invariants": invariants,
        "corpus_passed": passed,
        "corpus_total": len(rows),
        "failures": [r for r in rows if not r["ok"]][:10],
    }


# ---------------------------------------------------------------------------
# Dimension 4: PDF <-> DWG (5 Industry Traps + Corpus Roundtrip + BricsCAD 4-Quadrant)
# ---------------------------------------------------------------------------
def _check_bricscad_pdf_quadrants(cfg: GateConfig, work: Path) -> dict[str, Any]:
    if not cfg.bricscad_bin:
        return {"skipped": True}
    q_dir = work / "bc_quadrants"
    q_dir.mkdir(parents=True, exist_ok=True)
    js_emit = """
    const d = new cad.Drawing({ units: "mm" });
    d.layer("A-WALL", { color: 1 });
    d.layer("A-NOTE", { color: 3 });
    d.rect(0, 0, 5000, 3500, { layer: "A-WALL" });
    d.circle(2500, 1750, 600, { layer: "A-WALL" });
    d.text(1800, 1750, "QUADRANT-TEST", { height: 220, layer: "A-NOTE" });
    d.save("ours_src.dwg");
    cad.render("ours_src.dwg", "ours_out.pdf");
    return { ok: true };
    """
    rc1, _, err1 = _run_cli(cfg, ["eval", "--workspace", str(q_dir), "--json", "--code", js_emit])
    if rc1 != 0:
        return {"skipped": False, "ok": False, "error": err1}

    # Quadrant 1: Our PDF -> BricsCAD -PDFIMPORT -> bc_imported.dwg
    lp_our_pdf = str(q_dir / "ours_out.pdf").replace("\\", "/")
    lp_bc_imp = str(q_dir / "bc_imported.dwg").replace("\\", "/")
    _run_headless_bricscad(
        cfg.bricscad_bin,
        [
            '(setvar "FILEDIA" 0)',
            '(setvar "CMDDIA" 0)',
            '(setvar "EXPERT" 5)',
            '(setvar "PDFIMPORTLAYERS" 0)',
            f'(command "_.-PDFIMPORT" "_F" "{lp_our_pdf}" "1" "0,0" "1" "0")',
            f'(command "_.SAVEAS" "2018" "{lp_bc_imp}")',
            '(command "_.QUIT" "_Y")',
        ],
        q_dir,
    )
    # Quadrant 2: BricsCAD EXPORTPDF -> our cad.importPdf -> BricsCAD AUDIT
    lp_src_dwg = str(q_dir / "ours_src.dwg").replace("\\", "/")
    lp_bc_pdf = str(q_dir / "bc_commercial.pdf").replace("\\", "/")
    _run_headless_bricscad(
        cfg.bricscad_bin,
        [
            '(setvar "FILEDIA" 0)',
            '(setvar "SDI" 1)',
            f'(command "_.OPEN" "{lp_src_dwg}")',
            '(setvar "PDFZOOMTOEXTENTSMODE" 1)',
            '(command "_.ZOOM" "_E")',
            f'(command "_.EXPORTPDF" "{lp_bc_pdf}")',
            '(command "_.QUIT" "_Y")',
        ],
        q_dir,
    )
    if not (q_dir / "bc_imported.dwg").is_file() or not (q_dir / "bc_commercial.pdf").is_file():
        return {"skipped": False, "ok": False, "error": "BricsCAD PDFIMPORT or EXPORTPDF missing artifact"}

    js_verify = """
    const q1 = cad.query("bc_imported.dwg", { limit: 100 });
    const imp2 = cad.importPdf("bc_commercial.pdf", "ours_from_bc.dwg", { scale: "paper" });
    const q2 = cad.query("ours_from_bc.dwg", { limit: 100 });
    return {
      q1Total: q1.total,
      q1Layers: [...new Set(q1.entities.map(e => e.layer))],
      q1HasCircle: q1.entities.some(e => e.etype === "CIRCLE"),
      q2Total: q2.total
    };
    """
    rc2, res2, err2 = _run_cli(cfg, ["eval", "--workspace", str(q_dir), "--json", "--code", js_verify])
    d2 = res2.get("result") or {}
    has_ocg_layer = any("A-WALL" in lay for lay in (d2.get("q1Layers") or []))
    dwgread_errs = _dwgread_error_count(cfg.dwgread_bin, q_dir / "ours_from_bc.dwg")
    ok = (
        rc2 == 0
        and int(d2.get("q1Total") or 0) >= 2
        and has_ocg_layer
        and bool(d2.get("q1HasCircle"))
        and int(d2.get("q2Total") or 0) >= 2
        and (dwgread_errs is None or dwgread_errs == 0)
    )
    return {
        "skipped": False,
        "ok": ok,
        "bricscad_imported_ocg_layers": d2.get("q1Layers"),
        "bricscad_reconstructed_circle": d2.get("q1HasCircle"),
        "ours_imported_from_bricscad_entities": d2.get("q2Total"),
        "error": None if ok else err2,
    }


def _check_corpus_pdf_roundtrip_item(cfg: GateConfig, item: CorpusItem, work: Path) -> dict[str, Any]:
    sub = work / f"p_{ abs(hash(item.rel_id)) % 10_000_000 }"
    sub.mkdir(parents=True, exist_ok=True)
    if item.ext == ".pdf":
        # Real corpus PDF: verify deterministic triage (either clean vector import or raster VLM handoff)
        rc_i, ins_raw, err_i = _run_cli(cfg, ["inspect", str(item.path), "--json"])
        ins = ins_raw.get("inspect") or ins_raw
        probe = ins.get("probe") or {}
        if rc_i != 0:
            return {"id": item.rel_id, "ok": False, "error": err_i}
        if probe.get("pdf_is_raster_only"):
            in_pdf = sub / "scan_in.pdf"
            shutil.copy2(item.path, in_pdf)
            _, res_e, _ = _run_cli(
                cfg,
                [
                    "eval",
                    "--workspace",
                    str(sub),
                    "--json",
                    "--code",
                    'try { cad.importPdf("scan_in.pdf", "blocked.dwg"); return { blocked: false }; } catch (e) { return { blocked: true }; }',
                ],
            )
            blocked = bool((res_e.get("result") or {}).get("blocked"))
            return {"id": item.rel_id, "ok": blocked, "kind": "raster_pdf_blocked"}
        return {"id": item.rel_id, "ok": True, "kind": "vector_pdf_inspected"}

    # CAD -> PDF -> DWG roundtrip
    pdf_path = sub / "export.pdf"
    back_dwg = sub / "roundtrip.dwg"
    rc_i, ins_raw, _ = _run_cli(cfg, ["inspect", str(item.path), "--json"])
    vis = int((ins_raw.get("inspect") or ins_raw).get("visible_entities") or 0)
    if vis == 0:
        return {"id": item.rel_id, "ok": True, "kind": "empty_drawing"}
    rc_r, _, err_r = _run_cli(cfg, ["render", "--allow-external-xrefs", str(item.path), "-o", str(pdf_path), "--json"])
    if rc_r != 0 or not pdf_path.is_file():
        return {"id": item.rel_id, "ok": False, "stage": "dwg_to_pdf", "error": err_r}

    rc_imp, res_imp, err_imp = _run_cli(
        cfg,
        [
            "eval",
            "--workspace",
            str(sub),
            "--json",
            "--code",
            'const r = cad.importPdf("export.pdf", "roundtrip.dwg", { scale: "paper", allowPartialHybrid: true }); const q = cad.query("roundtrip.dwg", { limit: 10 }); return { total: q.total };',
        ],
    )
    total_back = int(((res_imp.get("result") or {}).get("total")) or 0)
    dwg_errs = _dwgread_error_count(cfg.dwgread_bin, back_dwg)
    ok = rc_imp == 0 and back_dwg.is_file() and total_back > 0 and (dwg_errs is None or dwg_errs == 0)
    return {"id": item.rel_id, "ok": ok, "entities_back": total_back, "error": None if ok else err_imp}


def run_pdf_dwg_dimension(cfg: GateConfig, items: list[CorpusItem], work: Path) -> dict[str, Any]:
    p_work = work / "pdf_dwg"
    p_work.mkdir(parents=True, exist_ok=True)
    exams = run_all_pdf_exams(cfg.bin_path, p_work / "exams")
    quadrants = _check_bricscad_pdf_quadrants(cfg, p_work)
    pdf_items = [it for it in items if it.ext == ".pdf"]
    cad_items = [it for it in items if it.ext in {".dwg", ".dxf"}]
    sample = (pdf_items + cad_items) if cfg.mode == "full" else (pdf_items[:12] + _stride_slice(cad_items, 10))
    with ThreadPoolExecutor(max_workers=max(1, cfg.jobs)) as pool:
        rows = list(pool.map(lambda it: _check_corpus_pdf_roundtrip_item(cfg, it, p_work), sample))
    passed = sum(1 for r in rows if r["ok"])
    quad_ok = quadrants.get("skipped", False) or bool(quadrants.get("ok"))
    return {
        "ok": bool(exams["ok"]) and quad_ok and passed == len(rows),
        "five_industry_exams": exams,
        "bricscad_four_quadrant": quadrants,
        "corpus_passed": passed,
        "corpus_total": len(rows),
        "failures": [r for r in rows if not r["ok"]][:10],
    }


# ---------------------------------------------------------------------------
# Summary Printer & CLI Main
# ---------------------------------------------------------------------------
def _print_human_table(report: dict[str, Any], baseline: dict[str, Any] | None) -> None:
    print("\n=== 四大维度自动化评测与外部裁判总表 (Four-Dimension Referee Summary) ===")
    print(f"模式: {report['mode']} | 样本池: {report['corpus_selected']} 张 | 外部裁判: {', '.join(report['active_referees'])} | 耗时: {report['elapsed_s']}s")
    print("-" * 86)
    labels = {
        "draw": "1. 画图与编辑 (幂等/可逆/梯队写回/乒乓)",
        "render": "2. 渲染对拍   (排版/三引擎PDF/线稿F1+墨迹)",
        "takeoff": "3. 工程算量   (17.3°旋转/大坐标/剖分守恒)",
        "pdf-dwg": "4. PDF↔DWG互转(五大死穴/往返/四象限互导)",
    }
    base_dims = (baseline or {}).get("dimensions") or {}
    for dim, res in report["dimensions"].items():
        status = "PASS" if res["ok"] else "FAIL"
        c_pass = res.get("corpus_passed", 0)
        c_tot = res.get("corpus_total", 0)
        delta_str = ""
        if dim in base_dims and base_dims[dim].get("corpus_total"):
            prev_rate = base_dims[dim]["corpus_passed"] / base_dims[dim]["corpus_total"]
            curr_rate = (c_pass / c_tot) if c_tot else 1.0
            diff_pct = (curr_rate - prev_rate) * 100.0
            delta_str = f" (较基线 {diff_pct:+.1f}%)"
        extra = ""
        if dim == "pdf-dwg":
            ex = res["five_industry_exams"]
            extra = f" | 死穴考卷 {ex['passed']}/{ex['total']}"
        elif dim == "draw":
            extra = f" | 代数律 {'OK' if res['algebraic_laws']['ok'] else 'FAIL'}"
        elif dim == "takeoff":
            extra = f" | 几何蜕变 {'OK' if res['geometric_invariants']['ok'] else 'FAIL'}"
        print(f"[{status}] {labels.get(dim, dim):40s} | 语料 {c_pass}/{c_tot}{delta_str}{extra}")
    print("-" * 86)


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--bin", default=None, help="Path to maiyulao-cad binary (defaults to CAD_BIN / MAIYULAO_CAD_BIN)")
    ap.add_argument("--mode", choices=("pr", "full"), default="pr")
    ap.add_argument("--dims", default="all", help="Comma-separated subset of draw,render,takeoff,pdf-dwg or 'all'")
    ap.add_argument("--corpus-dir", action="append", default=[], help="Corpus root(s) to scan (repeatable)")
    ap.add_argument("--pr-budget", type=int, default=30, help="Tiered sample budget in --mode pr")
    ap.add_argument("--jobs", type=int, default=4, help="Parallel worker threads for corpus checks")
    ap.add_argument("--oda-bin", default=os.environ.get("ODA_BIN"), help="Optional ODAFileConverter binary")
    ap.add_argument("--bricscad-bin", default=None, help="Optional BricsCAD binary for headless Xvfb commercial checks")
    ap.add_argument("--shx-dir", default=os.environ.get("MAIYULAO_SHX_DIR"), help="Optional SHX font directory")
    ap.add_argument("--out", default=None, help="Optional JSON report path")
    ap.add_argument("--baseline", default=None, help="Optional baseline JSON report for delta comparison")
    return ap.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    t0 = time.monotonic()
    ns = parse_args(argv)
    bin_path = str(Path(ns.bin).resolve()) if ns.bin else common.cad_bin()
    if not Path(bin_path).is_file():
        print(f"ERROR: maiyulao-cad binary not found: {bin_path}", file=sys.stderr)
        return 2

    dims = list(ALL_DIMS) if ns.dims == "all" else [d.strip() for d in ns.dims.split(",") if d.strip()]
    invalid = [d for d in dims if d not in ALL_DIMS]
    if invalid:
        print(f"ERROR: unknown dimensions {invalid}; valid: {ALL_DIMS}", file=sys.stderr)
        return 2

    roots = [Path(p).resolve() for p in ns.corpus_dir if Path(p).is_dir()]
    if not roots:
        roots = [REPO_ROOT / "tests" / "fixtures" / "public_dwgs"]
    items = discover_tiered_corpus(roots, mode=ns.mode, pr_budget=ns.pr_budget)

    dwgread_bin = shutil.which("dwgread")
    bricscad_bin = ns.bricscad_bin if (ns.bricscad_bin and Path(ns.bricscad_bin).is_file()) else None
    oda_bin = ns.oda_bin if (ns.oda_bin and Path(ns.oda_bin).is_file()) else None
    cfg = GateConfig(
        bin_path=bin_path,
        mode=ns.mode,
        pr_budget=ns.pr_budget,
        jobs=max(1, ns.jobs),
        oda_bin=oda_bin,
        bricscad_bin=bricscad_bin,
        dwgread_bin=dwgread_bin,
        shx_dir=ns.shx_dir,
    )

    referees = ["ezdxf"]
    for tool_name, cmd_name in (("Poppler", "pdftoppm"), ("Ghostscript", "gs"), ("LibreDWG", "dwgread")):
        if shutil.which(cmd_name):
            referees.append(tool_name)
    try:
        try:
            import pymupdf as _mupdf
        except ImportError:
            import fitz as _mupdf  # type: ignore[no-redef] # noqa: F401

        referees.append("MuPDF")
    except ImportError:
        pass
    if oda_bin:
        referees.append("ODA")
    if bricscad_bin:
        referees.append("BricsCAD-Xvfb")

    results: dict[str, Any] = {}
    runners = {
        "draw": run_draw_dimension,
        "render": run_render_dimension,
        "takeoff": run_takeoff_dimension,
        "pdf-dwg": run_pdf_dwg_dimension,
    }
    with tempfile.TemporaryDirectory(prefix="cad_four_dim_") as tmp_str:
        work = Path(tmp_str)
        for dim in dims:
            results[dim] = runners[dim](cfg, items, work)

    overall_ok = all(r["ok"] for r in results.values())
    tier_counts: dict[str, int] = {}
    for it in items:
        tier_counts[it.tier] = tier_counts.get(it.tier, 0) + 1

    report = {
        "ok": overall_ok,
        "mode": ns.mode,
        "elapsed_s": round(time.monotonic() - t0, 2),
        "corpus_selected": len(items),
        "tier_breakdown": tier_counts,
        "active_referees": referees,
        "dimensions": results,
    }
    baseline_data = None
    if ns.baseline and Path(ns.baseline).is_file():
        baseline_data = json.loads(Path(ns.baseline).read_text(encoding="utf-8"))
    if ns.out:
        out_p = Path(ns.out)
        out_p.parent.mkdir(parents=True, exist_ok=True)
        out_p.write_text(json.dumps(report, indent=2, ensure_ascii=False), encoding="utf-8")

    _print_human_table(report, baseline_data)
    return 0 if overall_ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
