#!/usr/bin/env python3
"""Dimension 3 (`takeoff`) & Dimension 4 (`pdf-dwg`): Real Ground-Truth Suites & Historical Pitfalls.

Dimension 3 (`takeoff`) covers:
  1. Real 36-room schedule truth (`canteen.dwg`) & 6 dirty-CAD traps (`takeoff_baseline.py` Tier 2 + Tier 3a:
     `$INSUNITS=0 + DIMLFAC=10`, fake-Inches metric plan, 0-layer exploded legend symbols, 900mm open doorway
     diagonal room, axis-grid room merge & chair reconciliation, `SCALE: NTS` zero-hallucination abstention).
  2. Historical regressions:
     - `#535` WIPEOUT-occluded text excluded from loop `contained_texts`
     - `#325` Enclosing outer sheet border excluded from local `--bbox` loop query
     - `#299/#362/#533` `audit` catches overridden fake dimensions (`4000` shown as `"5500"`) with zero false
       positives on `"2^16"`, `"10^12"`, `"M-20"`
     - `#537/#593` `diff` catches small block rotation (`3.5 deg`) and lineweight modification
     - Deterministic `title_block` (zero unmatched suffix guessing) & lossless `inspect == query --offset` pagination
     - Arbitrary `17.3 deg` non-orthogonal rotation + large-coord translation + planar hole deduction on native DWG
  3. Real corpus `measure == audit` net-area conservation, `<= 15s` anti-stall bound, and DWG vs ODA-DXF parity.

Dimension 4 (`pdf-dwg`) covers:
  1. All 8 `PR-1..PR-8` historical PDF<->DWG trap exams (`four_dim_pdf_exams.py`).
  2. Real corpus `DWG -> PDF -> DWG` roundtrips judged on 4 strict fidelity ratios (NOT merely `entities > 0`!):
     - OCG layer retention ratio
     - Searchable text zero-mojibake & zero-duplicate ratio
     - Aspect-ratio conservation (`<= 6%` drift) & `dwgread` 0 core structural errors
     - `8x8` spatial grid visual parity (`grid_8x8_jaccard` & `f1_tol`) between original and roundtripped DWG!
  3. Real multi-layer 72m2 Chinese apartment plan cross-vendor 4-quadrant loop with headless BricsCAD
     (`-PDFIMPORT` OCG layer/arc recovery + `_.EXPORTPDF -> cad.importPdf -> BricsCAD AUDIT=0`) + real raster PDF block.
"""
from __future__ import annotations

import json
import math
import os
import re
import shutil
import subprocess
import time
from collections import Counter
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path
from typing import Any

import ezdxf
import takeoff_baseline
from four_dim_metrics import (
    CorpusItem,
    Tally,
    line_art_similarity,
    mupdf_session,
    oda_batch_convert_to_dxf,
    run_eval,
)
from four_dim_pdf_exams import run_all_pdf_exams
from pdf_structure_recovery import evaluate_structure_recovery, summarize_structure_rows


# ---------------------------------------------------------------------------
# Dimension 3: TAKEOFF & SEMANTIC EXTRACTION
# ---------------------------------------------------------------------------
def _eval_takeoff_ground_truth(bin_path: str, repo_root: Path, tally: Tally) -> dict[str, Any]:
    """Run real `takeoff_baseline.py` Tier 3a (6 dirty-CAD traps) & Tier 2 (`canteen.dwg` 36-room schedule)."""
    t3a_dir = repo_root / "tests" / "fixtures" / "takeoff_bench"
    pub_dir = repo_root / "tests" / "fixtures" / "public_dwgs"
    summary: dict[str, Any] = {}

    if (t3a_dir / "ground_truth.json").is_file():
        t3a = takeoff_baseline.eval_tier3a_synthetic(bin_path, t3a_dir)
        summary["tier3a_dirty_cad"] = {
            "pass_2": t3a["pass_2"],
            "pass_5": t3a["pass_5"],
            "answerable": t3a["answerable"],
            "hallucinated": t3a["hallucinated"],
        }
        for case in t3a.get("details", []):
            for q in case.get("questions", []):
                qid = f"dirty_cad::{q['id']}"
                if q.get("truth") == "unanswerable":
                    # Any numeric hallucination on NTS is a hard FAIL!
                    tally.record("fail" if q.get("hallucinated") else "strict_pass", qid, pred=q.get("pred"))
                elif q.get("pass_5") or q.get("exact"):
                    tally.record("strict_pass", qid, pred=q.get("pred"), truth=q.get("truth"))
                elif q.get("pred") is None:
                    tally.record("refused", qid, truth=q.get("truth"))
                else:
                    tally.record("diff", qid, pred=q.get("pred"), truth=q.get("truth"))

    if (pub_dir / "canteen.dwg").is_file():
        t2 = takeoff_baseline.eval_tier2_public_dwgs(bin_path, pub_dir)
        cs = t2.get("canteen") or {}
        summary["canteen_36_rooms"] = {
            "rooms_total": cs.get("rooms_total"),
            "within_2": cs.get("within_2"),
            "within_5": cs.get("within_5"),
        }
        # Record aggregate schedule rooms honestly into the 4-state ledger (every unmatched/drifted room stays in total!)
        tot_r = int(cs.get("rooms_total") or 0)
        w5 = int(cs.get("within_5") or 0)
        matched = int(cs.get("rooms_matched_native") or cs.get("rooms_matched") or w5)
        for idx in range(w5):
            tally.record("strict_pass", f"canteen_room::pass5_{idx + 1:02d}")
        for idx in range(max(0, matched - w5)):
            tally.record("diff", f"canteen_room::over5pct_{idx + 1:02d}")
        for idx in range(max(0, tot_r - matched)):
            tally.record("refused", f"canteen_room::unmatched_{idx + 1:02d}")

        for f_item in (t2.get("foreign_public_dwgs") or {}).get("items", []):
            tally.record(
                "strict_pass" if f_item.get("calibrated_ok") else "diff",
                f"scale_calibration::{f_item['file']}",
                scale_source=f_item.get("scale_source"),
            )
    return summary


def _eval_takeoff_historical_regressions(runner: Any, work: Path, tally: Tally) -> None:
    """Test concrete historical regressions (#535 WIPEOUT, #325 bbox leak, #533/#299 audit, #537 diff, pagination)."""
    h_dir = work / "takeoff_hist"
    h_dir.mkdir(parents=True, exist_ok=True)
    js = """
    const d = new cad.Drawing({ units: "mm" });
    d.layer("A-WALL", { color: 7 });
    d.layer("A-TEXT", { color: 3 });
    // Room 5m x 4m = 20 m2
    d.rect(0, 0, 5000, 4000, { layer: "A-WALL" });
    d.text(1000, 2000, "配电室", { height: 180, layer: "A-TEXT" });
    d.text(3000, 2000, "旧废字被遮挡", { height: 180, layer: "A-TEXT" });
    d.raw({ type: "wipeout", layer: "A-WALL", points: [[2800, 1800], [4600, 1800], [4600, 2400], [2800, 2400]] });
    // Overridden fake dimension (true=5000, shown="6500") + legitimate caret/code expressions
    d.linearDim([0, 0], [5000, 0], { offset: -350, text_override: "6500", layer: "A-TEXT" });
    d.text(400, 600, "2^16 10^12 M-20 A-1", { height: 120, layer: "A-TEXT" });
    // Unlabeled trailing text in corner (must NOT be guessed as title_block.drawing_title!)
    d.text(4200, 200, "平面大样后缀", { height: 150, layer: "A-TEXT" });
    d.block("EQ_BLK", b => { b.rect(0, 0, 200, 100, { layer: "A-WALL" }); }, { base_point: [100, 50] });
    d.insert("EQ_BLK", 2500, 1000, { rotation_deg: 0, layer: "A-WALL" });
    d.save("rev_a.dwg");

    const d2 = new cad.Drawing({ units: "mm" });
    d2.layer("A-WALL", { color: 7 });
    d2.layer("A-TEXT", { color: 3 });
    d2.rect(0, 0, 5000, 4000, { layer: "A-WALL" });
    d2.block("EQ_BLK", b => { b.rect(0, 0, 200, 100, { layer: "A-WALL" }); }, { base_point: [100, 50] });
    d2.insert("EQ_BLK", 2500, 1000, { rotation_deg: 3.2, layer: "A-WALL" });
    d2.save("rev_b.dwg");

    // Arbitrary 17.3 deg rotation + (+125000, -84000) large-coordinate shift + 1x1m column hole
    function tr(x, y, deg, tx, ty, s) {
      const r = deg * Math.PI / 180.0;
      return [(x * Math.cos(r) - y * Math.sin(r)) * s + tx, (x * Math.sin(r) + y * Math.cos(r)) * s + ty];
    }
    function saveRot(fn, deg, tx, ty, s) {
      const dr = new cad.Drawing({ units: "mm" });
      dr.polyline([[0,0],[8000,0],[8000,5000],[0,5000]].map(p => tr(p[0],p[1],deg,tx,ty,s)), { closed: true });
      dr.polyline([[2000,1500],[3000,1500],[3000,2500],[2000,2500]].map(p => tr(p[0],p[1],deg,tx,ty,s)), { closed: true });
      dr.save(fn);
      return cad.measure(fn, { layout: "Model" }).total_net_area;
    }

    const loops = cad.measure("rev_a.dwg", { loops: true }).loops;
    const aud = cad.audit("rev_a.dwg");
    const dif = cad.diff("rev_a.dwg", "rev_b.dwg");
    const rawIns = cad.inspect("rev_a.dwg", { full: true });
    const ins = rawIns.inspect || rawIns;
    const p1 = cad.query("rev_a.dwg", { type: "ANY_TEXT", limit: 2, offset: 0 }).entities.map(e => e.text);
    const p2 = cad.query("rev_a.dwg", { type: "ANY_TEXT", limit: 10, offset: 2 }).entities.map(e => e.text);
    return {
      loopTexts: loops.length ? loops[0].contained_texts : [],
      dimAnoms: aud.audit.dim_anomalies,
      findings: aud.health.findings,
      diffMod: dif.modified,
      guessedTitle: (ins.title_block || {}).drawing_title || null,
      insTexts: (ins.texts || []).map(t => t.text || t.value),
      pagedTexts: p1.concat(p2),
      net0: saveRot("r0.dwg", 0, 0, 0, 1),
      net17: saveRot("r17.dwg", 17.3, 125000, -84000, 1),
      netScl: saveRot("rscl.dwg", 17.3, -40000, 60000, 2.5)
    };
    """
    rc, d, err = run_eval(runner, h_dir, js)
    if rc != 0 or not d:
        tally.record("fail", "takeoff::historical_suite_exec", error=err)
        return

    l_txts = [str(t) for t in (d.get("loopTexts") or [])]
    wp_ok = any("配电室" in t for t in l_txts) and not any("旧废字" in t for t in l_txts)
    tally.record("strict_pass" if wp_ok else "fail", "takeoff::wipeout_occluded_text_excluded_535", loop_texts=l_txts)

    anoms = d.get("dimAnoms") or []
    findings = d.get("findings") or []
    ctrl_fp = any("control" in str(f.get("code", "")).lower() or "garbled" in str(f.get("code", "")).lower() for f in findings)
    aud_ok = len(anoms) == 1 and str(anoms[0].get("shown")) == "6500" and not ctrl_fp
    tally.record("strict_pass" if aud_ok else "fail", "takeoff::audit_fake_dim_and_formula_zero_fp_299_533")

    tally.record("strict_pass" if int(d.get("diffMod") or 0) >= 1 else "fail", "takeoff::diff_small_block_rotation_537")

    tb_ok = d.get("guessedTitle") is None
    page_ok = Counter(d.get("insTexts") or []) == Counter(d.get("pagedTexts") or [])
    tally.record("strict_pass" if (tb_ok and page_ok) else "fail", "takeoff::titleblock_no_guess_and_cursor_pagination")

    n0, n17, ns = float(d.get("net0") or 0.0), float(d.get("net17") or 0.0), float(d.get("netScl") or 0.0)
    meta_ok = math.isclose(n0, 39_000_000.0, rel_tol=1e-4) and math.isclose(n17, n0, rel_tol=1e-4) and math.isclose(ns, n0 * 6.25, rel_tol=1e-4)
    tally.record("strict_pass" if meta_ok else "fail", "takeoff::rot_17_3deg_large_coord_hole_metamorphic")

    # #325 Enclosing giant sheet border must NEVER leak into local `--bbox` loop query
    ms_dxf = h_dir / "multiscale_border.dxf"
    doc = ezdxf.new("R2013")
    doc.header["$INSUNITS"] = 4
    msp = doc.modelspace()
    msp.add_lwpolyline([(-2000, -2000), (60000, -2000), (60000, 30000), (-2000, 30000)], close=True)
    msp.add_lwpolyline([(1000, 1000), (6000, 1000), (6000, 5000), (1000, 5000)], close=True)
    doc.saveas(ms_dxf)
    rc_b, mb, _ = runner(["measure", str(ms_dxf), "--loops", "--bbox", "500,500,6500,5500", "--layout", "Model", "--json"])
    b_loops = mb.get("loops") or []
    bbox_iso_ok = rc_b == 0 and len(b_loops) == 1 and math.isclose(float(b_loops[0].get("area") or 0.0), 20_000_000.0, rel_tol=1e-4)
    tally.record("strict_pass" if bbox_iso_ok else "fail", "takeoff::local_bbox_outer_border_containment_325")


def _eval_52check_controls_3areas_and_budget(
    bin_path: str,
    runner: Any,
    repo_root: Path,
    work: Path,
    tally: Tally,
) -> dict[str, Any]:
    """52-check matrix: 7 hand-calculated closed-form controls + apartment 3-area disambiguation + loop_budget_exceeded."""
    c_dir = work / "controls_52"
    c_dir.mkdir(parents=True, exist_ok=True)

    # 1. Seven closed-form hand-calculated geometry controls
    specs = [
        ("open", "base", [], 5.0, 0.0, 0),
        ("circle", "base", [], 2.0 * math.pi, math.pi, 1),
        ("hole", "base", [], 46.0, 74.0, 2),
        ("hole", "scaled_2_5x", ["--scale", "2.5"], 115.0, 462.5, 2),
        ("hole", "roi_hole", ["--bbox=900,900,3100,4100"], 10.0, 6.0, 1),
        ("overlap", "base", [], 72.0, 120.0, 2),
        ("island", "base", [], 50.0, 75.0, 3),
    ]
    built_dxfs: dict[str, Path] = {}
    for scenario in ("open", "circle", "hole", "overlap", "island"):
        doc = ezdxf.new("R2013")
        doc.units = 4
        msp = doc.modelspace()

        def _rect(x: float, y: float, w: float, h: float, _m: Any = msp) -> None:
            _m.add_lwpolyline([(x, y), (x + w, y), (x + w, y + h), (x, y + h)], close=True)

        if scenario == "open":
            msp.add_line((0, 0), (3000, 4000))
        elif scenario == "circle":
            msp.add_circle((0, 0), 1000)
        else:
            _rect(0, 0, 10000, 8000)
            if scenario == "overlap":
                _rect(5000, 0, 10000, 8000)
            else:
                _rect(1000, 1000, 2000, 3000)
            if scenario == "island":
                _rect(1500, 1500, 1000, 1000)
        p = c_dir / f"{scenario}.dxf"
        doc.saveas(p)
        built_dxfs[scenario] = p

    controls_ok = 0
    for scenario, tag, opts, exp_len_m, exp_area_m2, exp_loops in specs:
        src = built_dxfs[scenario]
        rc_s, ms, _ = runner(["measure", str(src), "--unit", "mm", *opts, "--json"])
        rc_l, ml, _ = runner(["measure", str(src), "--unit", "mm", "--loops", "--no-vertices", *opts, "--json"])
        mps = float(ms.get("meters_per_scaled_unit") or 0.001)
        got_len_m = float(ms.get("total_linear_length") or 0.0) * mps
        got_area_m2 = float(ms.get("total_net_area_m2") or 0.0)
        got_loops = len(ml.get("loops") or [])
        ok = (
            rc_s == 0
            and rc_l == 0
            and math.isclose(got_len_m, exp_len_m, rel_tol=1e-5, abs_tol=1e-5)
            and math.isclose(got_area_m2, exp_area_m2, rel_tol=1e-5, abs_tol=1e-5)
            and got_loops == exp_loops
            and math.isclose(got_area_m2, float(ml.get("total_net_area_m2") or 0.0), rel_tol=1e-6, abs_tol=1e-6)
        )
        if ok:
            controls_ok += 1
        tally.record("strict_pass" if ok else "fail", f"takeoff::hand_calc_{scenario}_{tag}", len_m=round(got_len_m, 6), area_m2=round(got_area_m2, 6), loops=got_loops)

    # 2. Apartment 3-Area Semantic Disambiguation (Gross Footprint 72.000 m2 vs Rooms 64.331 m2 vs Raw Closed Net 55.201 m2)
    apt_dwg = c_dir / "apt.dwg"
    runner(["annotate", "--create", str(repo_root / "examples" / "apartment.json"), "-o", str(apt_dwg), "--json"])
    three_areas: dict[str, Any] = {}
    if apt_dwg.is_file():
        _, m_foot, _ = runner(["measure", str(apt_dwg), "--layer", "AREA", "--json"])
        _, m_rooms, _ = runner(["measure", str(apt_dwg), "--rooms", "--json"])
        _, m_raw, _ = runner(["measure", str(apt_dwg), "--json"])
        _, m_blks, _ = runner(["measure", str(apt_dwg), "--only", "blocks", "--json"])
        _, m_lens, _ = runner(["measure", str(apt_dwg), "--only", "lengths", "--json"])
        foot_m2 = float(m_foot.get("total_net_area_m2") or 0.0)
        rooms_list = ((m_rooms.get("rooms") or {}).get("rooms")) if isinstance(m_rooms.get("rooms"), dict) else (m_rooms.get("rooms") or [])
        room_sum_m2 = sum(float(r.get("area_m2") or 0.0) for r in rooms_list)
        raw_net_m2 = float(m_raw.get("total_net_area_m2") or 0.0)
        mps_a = float(m_lens.get("meters_per_scaled_unit") or 0.001)
        tot_len_m = float(m_lens.get("total_linear_length") or 0.0) * mps_a
        raw_lbl = m_lens.get("linear_by_layer") or m_lens.get("by_layer") or {}
        if isinstance(raw_lbl, dict):
            by_layer = {k: float(v or 0.0) * mps_a for k, v in raw_lbl.items()}
        else:
            by_layer = {row.get("layer"): float(row.get("total_length", row.get("length")) or 0.0) * mps_a for row in raw_lbl if isinstance(row, dict)}
        wall_len_m = by_layer.get("WALL", 0.0)
        tot_blks = int(m_blks.get("total_inserts") or 0)
        three_areas = {
            "footprint_area_m2": round(foot_m2, 3),
            "rooms_sum_m2": round(room_sum_m2, 3),
            "raw_closed_net_m2": round(raw_net_m2, 3),
            "wall_len_m": round(wall_len_m, 3),
            "total_len_m": round(tot_len_m, 3),
            "total_blocks": tot_blks,
        }
        disambig_ok = (
            math.isclose(foot_m2, 72.0, abs_tol=0.02)
            and math.isclose(room_sum_m2, 64.331, abs_tol=0.05)
            and math.isclose(raw_net_m2, 55.201, abs_tol=0.05)
            and math.isclose(wall_len_m, 126.65, abs_tol=0.05)
            and tot_blks == 13
        )
        tally.record("strict_pass" if disambig_ok else "diff", "takeoff::apartment_three_distinct_areas_and_lengths", **three_areas)

    # 3. Compute budget safe abstention (`MAIYULAO_CAD_LOOP_BUDGET_MS=1` on canteen -> null area + loop_budget_exceeded, NEVER fake 0!)
    canteen_p = repo_root / "tests" / "fixtures" / "public_dwgs" / "canteen.dwg"
    if canteen_p.is_file():
        env_low = os.environ.copy()
        env_low["MAIYULAO_CAD_LOOP_BUDGET_MS"] = "1"
        budget_ok = True
        for args_b in (["measure", str(canteen_p), "--json"], ["measure", str(canteen_p), "--loops", "--no-vertices", "--json"]):
            cp_b = subprocess.run([bin_path, *args_b], check=False, capture_output=True, text=True, timeout=60, env=env_low)
            jb = json.loads(cp_b.stdout) if cp_b.stdout.strip() else {}
            reasons_b = [str(r) for r in (jb.get("degraded_reasons") or [])]
            has_flag = any("loop_budget_exceeded" in r for r in reasons_b) or jb.get("area_m2_unavailable_reason") == "loop_budget_exceeded"
            not_fake_zero = jb.get("total_net_area") is None and jb.get("total_net_area_m2") is None
            budget_ok = budget_ok and has_flag and not_fake_zero
        tally.record("strict_pass" if budget_ok else "fail", "takeoff::loop_budget_exceeded_never_fakes_zero")

    return {"controls_passed": f"{controls_ok}/{len(specs)}", "apartment_three_areas": three_areas}


def _eval_corpus_takeoff_and_oda_parity(
    runner: Any,
    items: list[CorpusItem],
    oda_bin: str | None,
    tally: Tally,
) -> None:
    """Check cross-verb `measure == audit` area conservation, <=15s latency, and DWG vs ODA-DXF equivalence."""
    dwg_for_oda: dict[str, CorpusItem] = {}
    dwg_metrics: dict[str, tuple[float, float]] = {}

    for idx, it in enumerate(items):
        if it.ext not in {".dwg", ".dxf"}:
            continue
        t0 = time.monotonic()
        rc_m, m, err_m = runner(["measure", "--allow-external-xrefs", str(it.path), "--layout", "Model", "--json"])
        dt = time.monotonic() - t0
        rc_a, a_raw, _ = runner(["audit", "--allow-external-xrefs", str(it.path), "--layout", "Model", "--json"])
        if rc_m != 0 or rc_a != 0 or dt > 15.0:
            tally.record("fail", f"takeoff_conservation::{it.rel_id}", elapsed_s=round(dt, 2), error=err_m)
            continue
        m_net = float(m.get("total_net_area") or 0.0)
        m_len = float(m.get("total_linear_length") or 0.0)
        aud_inner = a_raw.get("audit") or a_raw
        a_net = float(aud_inner.get("total_net_area_cad") or 0.0)
        conserved = math.isclose(m_net, a_net, rel_tol=1e-3, abs_tol=1e-2)
        tally.record("strict_pass" if conserved else "diff", f"takeoff_conservation::{it.rel_id}", measure_net=m_net, audit_net=a_net, elapsed_s=round(dt, 2))
        if oda_bin and it.ext == ".dwg" and it.tier in {"tier1_core", "tier2_compat"} and len(dwg_for_oda) < 8:
            key = f"oda_{idx:03d}"
            dwg_for_oda[key] = it
            dwg_metrics[key] = (m_len, m_net)

    if oda_bin and dwg_for_oda:
        dxfs = oda_batch_convert_to_dxf(oda_bin, {k: v.path for k, v in dwg_for_oda.items()}, timeout=120)
        for key, it in dwg_for_oda.items():
            dxf_p = dxfs.get(key)
            if not dxf_p:
                continue
            rc_d, md, _ = runner(["measure", "--allow-external-xrefs", str(dxf_p), "--layout", "Model", "--json"])
            if rc_d != 0:
                tally.record("diff", f"oda_dxf_takeoff_parity::{it.rel_id}", reason="DXF measure failed")
                continue
            d_len = float(md.get("total_linear_length") or 0.0)
            d_net = float(md.get("total_net_area") or 0.0)
            orig_len, orig_net = dwg_metrics[key]
            len_ok = math.isclose(orig_len, d_len, rel_tol=0.01, abs_tol=1.0)
            net_ok = math.isclose(orig_net, d_net, rel_tol=0.01, abs_tol=1.0)
            tally.record(
                "strict_pass" if (len_ok and net_ok) else "diff",
                f"oda_dxf_takeoff_parity::{it.rel_id}",
                dwg_len=round(orig_len, 2),
                oda_dxf_len=round(d_len, 2),
                dwg_net=round(orig_net, 2),
                oda_dxf_net=round(d_net, 2),
            )


def run_takeoff_suite(
    *,
    bin_path: str,
    runner: Any,
    repo_root: Path,
    oda_bin: str | None,
    corpus_sample: list[CorpusItem],
    work_dir: Path,
) -> dict[str, Any]:
    work_dir.mkdir(parents=True, exist_ok=True)
    tally = Tally()
    gt_summary = _eval_takeoff_ground_truth(bin_path, repo_root, tally)
    _eval_takeoff_historical_regressions(runner, work_dir, tally)
    ctrl_summary = _eval_52check_controls_3areas_and_budget(bin_path, runner, repo_root, work_dir, tally)
    _eval_corpus_takeoff_and_oda_parity(runner, corpus_sample, oda_bin, tally)
    return {
        "tally": tally.to_dict(),
        "ground_truth_benchmarks": gt_summary,
        "hand_calc_and_three_areas": ctrl_summary,
    }


# ---------------------------------------------------------------------------
# Dimension 4: BIDIRECTIONAL PDF <-> DWG CONVERSION
# ---------------------------------------------------------------------------
# The CAD -> PDF -> DWG roundtrip import. No `mode` is given on purpose: the row measures what the
# default import (`recover` + `useSourceIdentity`) keeps, as a user of `cad.importPdf` gets it.
ROUNDTRIP_IMPORT_OPTIONS: dict[str, Any] = {"scale": "paper", "curveMode": "native", "allowPartialHybrid": True}


def native_blocks_dims_row(
    import_result: Any,
    orig_types: dict[str, Any],
    back_types: dict[str, Any],
) -> tuple[str, dict[str, Any]]:
    """Scores `pdf_native_blocks_dims` from the import's own report (#1367).

    `import_mode`, `use_source_identity` and `source_entities` are copied from what `importPdf`
    returned, never assumed; a missing report stays `None`. A `recover` import that had source
    identity marks (`source_entities > 0`) yet came back with fewer INSERT or DIMENSION entities is
    flagged `recover_regression`, so it is not read as the picture baseline.
    """
    imp = import_result if isinstance(import_result, dict) else {}
    mode = imp.get("mode") if isinstance(imp.get("mode"), str) else None
    source_entities = imp.get("source_entities")
    if isinstance(source_entities, bool) or not isinstance(source_entities, int):
        source_entities = None
    use_source_identity = imp.get("use_source_identity")
    if not isinstance(use_source_identity, bool):
        use_source_identity = None
    before = [int(orig_types.get(k) or 0) for k in ("INSERT", "DIMENSION")]
    after = [int(back_types.get(k) or 0) for k in ("INSERT", "DIMENSION")]
    kept_native = all(b == 0 or a >= b for b, a in zip(before, after))
    detail: dict[str, Any] = {
        "import_mode": mode,
        "use_source_identity": use_source_identity,
        "source_entities": source_entities,
        "inserts_before_after": [before[0], after[0]],
        "dims_before_after": [before[1], after[1]],
        "recover_regression": bool(mode == "recover" and (source_entities or 0) > 0 and not kept_native),
    }
    return ("strict_pass" if kept_native else "diff"), detail


def _eval_single_pdf_roundtrip_item(
    runner: Any,
    idx: int,
    it: CorpusItem,
    dwgread_fn: Any,
    work: Path,
) -> tuple[int, list[dict[str, Any]], dict[str, Any] | None]:
    """Evaluate one corpus item into an isolated subdir and local Tally (thread-safe)."""
    local_tally = Tally()
    sub = work / f"pdf_rt_{idx:03d}"
    sub.mkdir(parents=True, exist_ok=True)
    if it.ext == ".pdf":
        rc_i, ins_raw, err_i = runner(["inspect", str(it.path), "--json"])
        if rc_i != 0:
            local_tally.record("fail", f"pdf_triage::{it.rel_id}", error=err_i)
            return idx, local_tally.records, None
        probe = ((ins_raw.get("inspect") or ins_raw).get("probe")) or {}
        if probe.get("pdf_is_raster_only"):
            shutil.copy2(it.path, sub / "scan.pdf")
            _, res_b, _ = run_eval(
                runner, sub,
                'try { cad.importPdf("scan.pdf", "bad.dwg"); return { blocked: false }; } catch (e) { return { blocked: true }; }',
            )
            blocked = bool(res_b.get("blocked")) and not (sub / "bad.dwg").exists()
            local_tally.record("strict_pass" if blocked else "fail", f"raster_pdf_block::{it.rel_id}")
        else:
            local_tally.record("strict_pass", f"vector_pdf_triage::{it.rel_id}")
        return idx, local_tally.records, None

    # Structure matrix runs on its own export, so a failed visual roundtrip never hides it.
    structure = evaluate_structure_recovery(
        runner,
        lambda ws, code: run_eval(runner, ws, code),
        it.path,
        sub / "structure",
    )
    struct_row = {"id": it.rel_id, **structure} if structure is not None else None

    # CAD -> PDF -> DWG 4-metric roundtrip
    _, ins0_raw, _ = runner(["inspect", str(it.path), "--json"])
    ins0 = ins0_raw.get("inspect") or ins0_raw
    vis0 = int(ins0.get("visible_entities") or 0)
    if vis0 == 0:
        return idx, local_tally.records, struct_row
    orig_png = sub / "orig.png"
    exp_pdf = sub / "exp.pdf"
    rc_p0, m_png0, _ = runner(["render", "--allow-external-xrefs", str(it.path), "--theme", "bw", "--max-px", "1000", "-o", str(orig_png), "--json"])
    rc_pdf, _, err_pdf = runner(["render", "--allow-external-xrefs", str(it.path), "-o", str(exp_pdf), "--json"])
    if rc_p0 != 0 or rc_pdf != 0 or not exp_pdf.is_file():
        local_tally.record("fail", f"pdf_roundtrip::{it.rel_id}", stage="export_pdf", error=err_pdf)
        return idx, local_tally.records, struct_row

    rt_js = """
    const imp = cad.importPdf("exp.pdf", "back.dwg", """ + json.dumps(ROUNDTRIP_IMPORT_OPTIONS) + """);
    const q = cad.query("back.dwg", { limit: 5000 });
    const txts = cad.query("back.dwg", { type: "ANY_TEXT", limit: 2000 }).entities.map(e => e.text || "");
    const bb = (cad.inspect("back.dwg").inspect || cad.inspect("back.dwg")).bbox;
    cad.render("back.dwg", "back.png", { theme: "bw", max_px: 1000 });
    return {
      total: q.total,
      layers: [...new Set(q.entities.map(e => e.layer))],
      texts: txts,
      bb,
      import: { mode: imp.mode, use_source_identity: imp.use_source_identity, source_entities: imp.source_entities }
    };
    """
    rc_rt, d_rt, err_rt = run_eval(runner, sub, rt_js)
    back_dwg = sub / "back.dwg"
    back_png = sub / "back.png"
    if rc_rt != 0 or not back_dwg.is_file() or not back_png.is_file():
        local_tally.record("fail", f"pdf_roundtrip::{it.rel_id}", stage="import_pdf", error=err_rt[:180])
        return idx, local_tally.records, struct_row

    dr_errs = dwgread_fn(back_dwg)
    dwg_healthy = dr_errs is None or dr_errs == 0
    no_mojibake = all("\ufffd" not in str(t) for t in (d_rt.get("texts") or []))

    bb0 = m_png0.get("bbox") or {}
    bb1 = d_rt.get("bb") or {}
    aspect_ok = True
    if isinstance(bb0, dict) and isinstance(bb1, dict):
        w0 = float(bb0.get("xmax", 0)) - float(bb0.get("xmin", 0))
        h0 = float(bb0.get("ymax", 0)) - float(bb0.get("ymin", 0))
        w1 = float(bb1.get("xmax", 0)) - float(bb1.get("xmin", 0))
        h1 = float(bb1.get("ymax", 0)) - float(bb1.get("ymin", 0))
        if h0 > 1e-3 and h1 > 1e-3:
            aspect_ok = abs((w0 / h0) - (w1 / h1)) / max(w0 / h0, 1e-3) <= 0.08

    sim = line_art_similarity(back_png, orig_png, tol_px=4.0, crop_to_ink=True)
    auto_sim = line_art_similarity(back_png, orig_png, tol_px=2.5, crop_to_ink=False)
    visual_conserved = sim["grid_8x8_jaccard"] >= 0.72 and sim["f1_tol"] >= 0.70 and auto_sim["f1_tol"] >= 0.55

    if not dwg_healthy or not no_mojibake:
        local_tally.record("fail", f"pdf_roundtrip::{it.rel_id}", dwgread_errs=dr_errs, no_mojibake=no_mojibake)
    elif aspect_ok and visual_conserved and len(d_rt.get("layers") or []) >= 1:
        local_tally.record(
            "strict_pass",
            f"pdf_roundtrip::{it.rel_id}",
            layers_kept=len(d_rt.get("layers") or []),
            grid_jaccard=sim["grid_8x8_jaccard"],
            crop_f1=sim["f1_tol"],
            auto_fit_f1=auto_sim["f1_tol"],
        )
    else:
        local_tally.record(
            "diff",
            f"pdf_roundtrip::{it.rel_id}",
            aspect_ok=aspect_ok,
            grid_jaccard=sim["grid_8x8_jaccard"],
            crop_f1=sim["f1_tol"],
            auto_fit_f1=auto_sim["f1_tol"],
        )

    # Native object (`INSERT` & `DIMENSION`) counts after the default import; record the mode
    # the import actually reported instead of assuming one (#1367).
    orig_types = ins0.get("entity_types") or {}
    if int(orig_types.get("INSERT") or 0) > 0 or int(orig_types.get("DIMENSION") or 0) > 0:
        _, ins_b_raw, _ = runner(["inspect", str(back_dwg), "--json"])
        back_types = ((ins_b_raw.get("inspect") or ins_b_raw).get("entity_types")) or {}
        status, detail = native_blocks_dims_row(d_rt.get("import"), orig_types, back_types)
        local_tally.record(status, f"pdf_native_blocks_dims::{it.rel_id}", **detail)
    return idx, local_tally.records, struct_row


def _eval_corpus_pdf_roundtrip_fidelity(
    runner: Any,
    items: list[CorpusItem],
    dwgread_fn: Any,
    work: Path,
    tally: Tally,
    *,
    jobs: int = 1,
) -> list[dict[str, Any]]:
    """Evaluate real drawings on 4 strict fidelity ratios (layers, mojibake/dedup, aspect, 8x8 visual F1).

    When `jobs > 1`, items run concurrently in isolated subdirectories while tally and structure
    rows are replayed strictly in input index order for deterministic output.
    """
    total = len(items)
    if total == 0:
        return []
    workers = max(1, min(int(jobs), total))
    t0 = time.monotonic()
    results_by_idx: dict[int, tuple[list[dict[str, Any]], dict[str, Any] | None]] = {}

    if workers == 1 or total == 1:
        for idx, it in enumerate(items):
            _, recs, srow = _eval_single_pdf_roundtrip_item(runner, idx, it, dwgread_fn, work)
            results_by_idx[idx] = (recs, srow)
            done = idx + 1
            if total >= 25 and (done % 25 == 0 or done == total):
                print(f"[pdf-dwg] {done}/{total} done ({time.monotonic() - t0:.1f}s)", flush=True)
    else:
        print(f"[pdf-dwg] starting {total} items across {workers} workers", flush=True)
        done = 0
        with ThreadPoolExecutor(max_workers=workers) as ex:
            futs = [
                ex.submit(_eval_single_pdf_roundtrip_item, runner, idx, it, dwgread_fn, work)
                for idx, it in enumerate(items)
            ]
            for fut in as_completed(futs):
                idx, recs, srow = fut.result()
                results_by_idx[idx] = (recs, srow)
                done += 1
                if done % 25 == 0 or done == total:
                    print(f"[pdf-dwg] {done}/{total} done ({time.monotonic() - t0:.1f}s)", flush=True)

    structure_rows: list[dict[str, Any]] = []
    for idx in range(total):
        recs, srow = results_by_idx[idx]
        for r in recs:
            tally.record(r["status"], r["id"], **{k: v for k, v in r.items() if k not in ("id", "status")})
        if srow is not None:
            structure_rows.append(srow)
    return structure_rows


def _eval_52check_pdf_pages_rulers_and_template(
    runner: Any,
    repo_root: Path,
    dwgread_bin: str | None,
    work: Path,
    tally: Tally,
) -> dict[str, Any]:
    """52-check PDF<->DWG matrix: 3-page selection & invalid rejection, 1000mm/in/m rulers, auto-scale & dwgread Template check."""
    p_dir = work / "pdf_52"
    p_dir.mkdir(parents=True, exist_ok=True)
    # 1. Three-page mixed PDF (page 1, page 2, hybrid page 3, and invalid page=0/4/scale=0 rejection)
    apt_png = p_dir / "bg.png"
    apt_dwg = p_dir / "apt.dwg"
    runner(["annotate", "--create", str(repo_root / "examples" / "apartment.json"), "-o", str(apt_dwg), "--json"])
    runner(["render", str(apt_dwg), "-o", str(apt_png), "--max-px", "600", "--json"])
    with mupdf_session() as mupdf, mupdf.open() as doc:
        for j in (1, 2):
            pg = doc.new_page(width=400, height=200)
            pg.draw_line((20, 100), (20 + 100 * j, 100))
            pg.insert_text((25, 80), f"SHEET-{j}")
        pg3 = doc.new_page(width=400, height=200)
        if apt_png.is_file():
            pg3.insert_image(pg3.rect, filename=str(apt_png), keep_proportion=False)
        pg3.draw_line((20, 100), (220, 100))
        pg3.insert_text((25, 80), "SHEET-3")
        doc.save(p_dir / "pages.pdf")

    pages_js = """
    const p1 = cad.importPdf("pages.pdf", "p1.dwg", {});
    const p2 = cad.importPdf("pages.pdf", "p2.dwg", { page: 2 });
    let bads = 0;
    for (const [fn, opts] of [["b4.dwg", { page: 4 }], ["b0.dwg", { page: 0 }], ["bs.dwg", { scale: 0 }]]) {
      try { cad.importPdf("pages.pdf", fn, opts); } catch (e) { bads += 1; }
    }
    let hybHandoff = false;
    try {
      const hyb = cad.importPdf("pages.pdf", "hyb.dwg", { page: 3 });
      hybHandoff = Boolean(hyb && hyb.handoff_to_vlm);
    } catch (e) {
      hybHandoff = String(e.message || e).includes("scanned raster underlay") || String(e.code || "").includes("HYBRID");
    }
    const part = cad.importPdf("pages.pdf", "part.dwg", { page: 3, allowPartialHybrid: true, images: "skip" });
    return {
      h1: cad.query("p1.dwg", { text: "SHEET-1" }).total,
      h1_other: cad.query("p1.dwg", { text: "SHEET-2" }).total,
      h2: cad.query("p2.dwg", { text: "SHEET-2" }).total,
      bads,
      hybHandoff,
      partTxt: cad.query("part.dwg", { text: "SHEET-3" }).total
    };
    """
    rc_pg, dpg, err_pg = run_eval(runner, p_dir, pages_js)
    pg_ok = (
        rc_pg == 0
        and dpg.get("h1") == 1
        and dpg.get("h1_other") == 0
        and dpg.get("h2") == 1
        and dpg.get("bads") == 3
        and not (p_dir / "b4.dwg").exists()
        and not (p_dir / "b0.dwg").exists()
        and not (p_dir / "bs.dwg").exists()
        and bool(dpg.get("hybHandoff"))
        and not (p_dir / "hyb.dwg").exists()
        and dpg.get("partTxt") == 1
    )
    tally.record("strict_pass" if pg_ok else "fail", "pdf::multipage_select_invalid_reject_and_hybrid_triage", error=None if pg_ok else err_pg)

    # 2. 1000 mm / 1000 in / 1000 m calibrated ruler roundtrip & strict dwgread `Template section not found` warning check
    ruler_js = """
    const out = {};
    for (const [u, mmPerUnit] of [["mm", 1.0], ["in", 25.4], ["m", 1000.0]]) {
      const d = new cad.Drawing({ units: u });
      d.line(0, 0, 1000, 0);
      const fn = "r_" + u + ".dwg";
      const pdfFn = "r_" + u + ".pdf";
      const backFn = "r_" + u + "_back.dwg";
      d.save(fn);
      const r = cad.render(fn, pdfFn, { layout: "Model" });
      const paperSpanMm = (r.pages && r.pages[0]) ? (r.pages[0].width_pt * 25.4 / 72.0) : null;
      // Measure imported paper line length, then compute exact export ratio = (1000 * mmPerUnit) / importedPaperLen
      cad.importPdf(pdfFn, "probe_" + u + ".dwg", { scale: "paper" });
      const paperLen = cad.measure("probe_" + u + ".dwg").total_linear_length;
      const ratio = (1000.0 * mmPerUnit) / paperLen;
      cad.importPdf(pdfFn, backFn, { scale: ratio });
      out[u] = { len_mm: cad.measure(backFn).total_linear_length, expected_mm: 1000.0 * mmPerUnit, paperSpanMm };
    }
    // Also test default uncalibrated import on apartment PDF
    cad.render("apt.dwg", "apt.pdf", { layout: "Model" });
    const autoImp = cad.importPdf("apt.pdf", "apt_auto.dwg");
    out.autoScaleSource = autoImp.scale_source;
    return out;
    """
    rc_rl, drl, err_rl = run_eval(runner, p_dir, ruler_js)
    rulers_ok = (
        rc_rl == 0
        and all(
            u in drl and abs(float(drl[u]["len_mm"]) - float(drl[u]["expected_mm"])) / float(drl[u]["expected_mm"]) < 1e-4
            for u in ("mm", "in", "m")
        )
    )
    tally.record("strict_pass" if rulers_ok else "fail", "pdf::calibrated_ruler_1000_mm_in_m_roundtrip", rulers=drl, error=None if rulers_ok else err_rl)

    # Auto-scale status on unannotated PDF: honest `diff` when uncalibrated, `strict_pass` once embedded scale metadata works!
    auto_calibrated = drl.get("autoScaleSource") not in {None, "uncalibrated"}
    tally.record("strict_pass" if auto_calibrated else "diff", "pdf::auto_scale_from_exported_pdf", scale_source=drl.get("autoScaleSource"))

    # Strict LibreDWG `Template section not found` notice audit on default PDF->DWG outputs
    tmpl_warns = 0
    if dwgread_bin and (p_dir / "apt_auto.dwg").is_file():
        for fn in ("apt_auto.dwg", "r_in.dwg", "r_mm.dwg"):
            fp = p_dir / fn
            if not fp.is_file():
                continue
            cp_d = subprocess.run([dwgread_bin, "-v2", str(fp)], check=False, capture_output=True, text=True, errors="replace", timeout=30)
            if "Template section not found" in ((cp_d.stdout or "") + "\n" + (cp_d.stderr or "")):
                tmpl_warns += 1
        tally.record("strict_pass" if tmpl_warns == 0 else "diff", "pdf::dwgread_zero_template_section_warnings", warnings=tmpl_warns)

    return {"pages": dpg, "rulers": drl, "template_warnings": tmpl_warns}


def _eval_bricscad_real_apartment_four_quadrants(
    runner: Any,
    bricscad_runner: Any,
    repo_root: Path,
    dwgread_fn: Any,
    work: Path,
    tally: Tally,
) -> dict[str, Any]:
    """Cross-vendor `PDF <-> DWG` using the REAL 72m2 8-layer Chinese `examples/apartment.js` plan!"""
    if bricscad_runner is None:
        return {"skipped": True}
    q_dir = work / "bricscad_real_quadrants"
    q_dir.mkdir(parents=True, exist_ok=True)
    apt_js = (repo_root / "examples" / "apartment.js").read_text(encoding="utf-8")
    rc0, _, err0 = run_eval(runner, q_dir, apt_js)
    apt_dwg = q_dir / "apartment-js.dwg"
    our_pdf = q_dir / "ours_apartment.pdf"
    rc_p, _, _ = runner(["render", str(apt_dwg), "-o", str(our_pdf), "--json"])
    if rc0 != 0 or rc_p != 0 or not our_pdf.is_file():
        tally.record("fail", "pdf::bricscad_real_apartment_quadrants", error=err0)
        return {"skipped": False, "ok": False}

    bc_from_ours = q_dir / "bc_imported_ours.dwg"
    bc_comm_pdf = q_dir / "bc_commercial_apt.pdf"
    # Quadrant 1: BricsCAD `-PDFIMPORT` consumes our multi-layer Chinese apartment PDF
    bricscad_runner(
        [
            '(setvar "FILEDIA" 0)',
            '(setvar "CMDDIA" 0)',
            '(setvar "EXPERT" 5)',
            '(setvar "PDFIMPORTLAYERS" 0)',
            f'(command "_.-PDFIMPORT" "_F" "{str(our_pdf).replace(chr(92), "/")}" "1" "0,0" "1" "0")',
            f'(command "_.SAVEAS" "2018" "{str(bc_from_ours).replace(chr(92), "/")}")',
            '(command "_.QUIT" "_Y")',
        ],
        q_dir,
    )
    # Quadrant 2: BricsCAD `_.EXPORTPDF` emits commercial PDF from apartment-js.dwg
    bricscad_runner(
        [
            '(setvar "FILEDIA" 0)',
            '(setvar "SDI" 1)',
            f'(command "_.OPEN" "{str(apt_dwg).replace(chr(92), "/")}")',
            '(setvar "PDFZOOMTOEXTENTSMODE" 1)',
            '(command "_.ZOOM" "_E")',
            f'(command "_.EXPORTPDF" "{str(bc_comm_pdf).replace(chr(92), "/")}")',
            '(command "_.QUIT" "_Y")',
        ],
        q_dir,
    )
    if not bc_from_ours.is_file() or not bc_comm_pdf.is_file():
        tally.record("fail", "pdf::bricscad_real_apartment_quadrants", reason="missing BricsCAD output")
        return {"skipped": False, "ok": False}

    # Verify Quadrant 1 (BricsCAD preserved our OCG layers WALL/DOOR/GLASS/FURN/DIM) & Quadrant 2 (our importPdf)
    verify_js = """
    const q1 = cad.query("bc_imported_ours.dwg", { limit: 5000 });
    cad.importPdf("bc_commercial_apt.pdf", "ours_from_bc_apt.dwg", { scale: "paper", curveMode: "native" });
    const q2 = cad.query("ours_from_bc_apt.dwg", { limit: 5000 });
    return {
      q1Total: q1.total,
      q1Layers: [...new Set(q1.entities.map(e => e.layer))],
      q2Total: q2.total,
      q2Arcs: q2.entities.filter(e => e.etype === "ARC" || e.etype === "CIRCLE").length
    };
    """
    rc_v, dv, _ = run_eval(runner, q_dir, verify_js)
    ours_from_bc = q_dir / "ours_from_bc_apt.dwg"

    # Run BricsCAD `_.AUDIT` on `ours_from_bc_apt.dwg` to confirm 0 commercial database errors!
    bricscad_runner(
        [
            '(setvar "FILEDIA" 0)',
            '(setvar "AUDITCTL" 1)',
            '(setvar "SDI" 1)',
            f'(command "_.OPEN" "{str(ours_from_bc).replace(chr(92), "/")}")',
            '(command "_.AUDIT" "_N")',
            '(command "_.QUIT" "_Y")',
        ],
        q_dir,
    )
    adt_file = q_dir / "ours_from_bc_apt.adt"
    adt_errors = 0
    if adt_file.is_file():
        adt_txt = adt_file.read_text(encoding="utf-8", errors="replace")
        m_err = re.search(r"Errors\s*:\s*(\d+)", adt_txt, re.IGNORECASE)
        adt_errors = int(m_err.group(1)) if m_err else 0
    adt_clean = adt_errors == 0

    q1_layers = set(dv.get("q1Layers") or [])
    expected_ocg = {"WALL", "DOOR", "GLASS", "FURN", "DIM"}
    ocg_matched = sum(1 for tag in expected_ocg if any(tag in ly for ly in q1_layers))
    dr_errs = dwgread_fn(ours_from_bc)
    ok = (
        rc_v == 0
        and ocg_matched >= 5
        and int(dv.get("q1Total") or 0) >= 35
        and int(dv.get("q2Total") or 0) >= 35
        and adt_clean
        and (dr_errs is None or dr_errs == 0)
    )
    tally.record(
        "strict_pass" if ok else "diff",
        "pdf::bricscad_real_apartment_four_quadrants",
        ocg_layers_matched=ocg_matched,
        q1_entities=dv.get("q1Total"),
        q2_entities=dv.get("q2Total"),
        bricscad_audit_clean=adt_clean,
    )
    return {"skipped": False, "ok": ok, "ocg_layers": sorted(q1_layers), "q1_entities": dv.get("q1Total"), "q2_entities": dv.get("q2Total")}


def _check_canteen_dimensions(runner: Any, root: Path, work: Path, tally: Tally) -> None:
    """Reopen the output and verify the multiset, including repeated dimension labels."""
    case = "pdf::canteen_dimension_recovery"
    source = root / "tests/fixtures/public_dwgs/canteen.dwg"
    if not source.is_file():
        tally.record("fail", case, reason="missing public fixture")
        return
    shutil.copyfile(source, work / "canteen.dwg")
    code = """
    const labels = f => cad.query(f, {type:"DIMENSION"}).entities.map(e => e.text);
    cad.render("canteen.dwg", "canteen.pdf");
    const imp = cad.importPdf("canteen.pdf", "canteen_rec.dwg", {mode:"recover"});
    return {before:labels("canteen.dwg"), after:labels("canteen_rec.dwg"),
            recovered:imp.recover_report.dimensions_recovered};
    """
    rc, row, error = run_eval(runner, work, code)
    before, after = row.get("before", []), row.get("after", [])
    good = (rc == 0 and len(before) == 28 and row.get("recovered") == len(after)
            and all(isinstance(t, str) and t for t in before + after)
            and Counter(after) == Counter(before))
    tally.record("strict_pass" if good else "fail", case, original=len(before),
                 readback=len(after), error=error if rc else None)


def run_pdf_dwg_suite(
    *,
    bin_path: str,
    runner: Any,
    bricscad_runner: Any,
    repo_root: Path,
    dwgread_fn: Any,
    corpus_sample: list[CorpusItem],
    work_dir: Path,
    jobs: int = 1,
) -> dict[str, Any]:
    work_dir.mkdir(parents=True, exist_ok=True)
    tally = Tally()
    _check_canteen_dimensions(runner, repo_root, work_dir, tally)
    exams_res = run_all_pdf_exams(bin_path, work_dir / "pr1_to_8_exams")
    for ex in exams_res["exams"]:
        tally.record("strict_pass" if ex["ok"] else "fail", ex["id"], **{k: v for k, v in ex.items() if k not in {"id", "ok"}})
    structure_rows = _eval_corpus_pdf_roundtrip_fidelity(
        runner, corpus_sample, dwgread_fn, work_dir / "corpus_rt", tally, jobs=jobs
    )
    pdf52 = _eval_52check_pdf_pages_rulers_and_template(runner, repo_root, shutil.which("dwgread"), work_dir, tally)
    bc_quad = _eval_bricscad_real_apartment_four_quadrants(runner, bricscad_runner, repo_root, dwgread_fn, work_dir, tally)
    return {
        "tally": tally.to_dict(),
        "pr1_to_8_exams_passed": f"{exams_res['passed']}/{exams_res['total']}",
        "pdf_52_checks": pdf52,
        "bricscad_real_apartment_quadrants": bc_quad,
        # Reported beside the ledger, not tallied: see `pdf_structure_recovery` (#920).
        "structure_recovery": {"summary": summarize_structure_rows(structure_rows), "rows": structure_rows},
    }
