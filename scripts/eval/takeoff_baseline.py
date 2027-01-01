#!/usr/bin/env python3
"""Unified 2D Semantic Takeoff Benchmark Runner for maiyulao-cad (Issue #209).

Evaluates a maiyulao-cad binary across 3 complementary public tiers + an optional
local private dirty-drawing manifest:

  Tier 1 : ScaledDrawingBench v0.1 (CC BY 4.0, PDF vector input + international scales + NTS)
  Tier 2 : Public real DWGs (canteen.dwg 36-room schedule truth + 4 foreign imperial/metric DWGs)
  Tier 3a: 6 sanitized synthetic dirty-CAD DXFs (tests/fixtures/takeoff_bench/)
  Tier 3b: Optional local private real-drawing manifest (--private-manifest, never committed)

Scoring aligns with ScaledDrawingBench conventions:
  - Numeric items : Within 2%, Within 5% (Phase-1 gate), MAPE
  - Count items   : Exact Match
  - NTS / uncalibrated traps : Hallucination Rate (must be 0%)
"""

from __future__ import annotations

import argparse
import json
import os
import re
import statistics
import subprocess
import time
from pathlib import Path
from typing import Any

REPO_ROOT = Path(__file__).resolve().parents[2]
DEFAULT_SDB_DIR = REPO_ROOT / "outputs" / "takeoff-bench" / "sdb-sample"
DEFAULT_PUBLIC_DWGS = REPO_ROOT / "tests" / "fixtures" / "public_dwgs"
DEFAULT_TIER3A_DIR = REPO_ROOT / "tests" / "fixtures" / "takeoff_bench"


def run_cli(bin_path: str, args: list[str], timeout: int = 90) -> tuple[int, dict[str, Any] | None, str, float]:
    t0 = time.perf_counter()
    try:
        p = subprocess.run([bin_path, *args], capture_output=True, text=True, timeout=timeout)
        dt = time.perf_counter() - t0
    except subprocess.TimeoutExpired:
        return 124, None, f"TIMEOUT after {timeout}s", time.perf_counter() - t0
    payload = None
    out = p.stdout.strip()
    if out:
        try:
            payload = json.loads(out)
        except json.JSONDecodeError:
            # Some errors append a non-JSON footer line after the JSON object
            idx = out.rfind("}")
            if idx != -1:
                try:
                    payload = json.loads(out[: idx + 1])
                except json.JSONDecodeError:
                    payload = None
    return p.returncode, payload, (p.stderr or out)[:300], dt


def rel_err(pred: float, truth: float) -> float:
    return abs(pred - truth) / max(abs(truth), 1e-12)


# ---------------------------------------------------------------------------
# Tier 1: ScaledDrawingBench (PDF input)
# ---------------------------------------------------------------------------
def eval_tier1_sdb(bin_path: str, sdb_dir: Path) -> dict[str, Any]:
    q_path = sdb_dir / "questions.jsonl"
    if not q_path.exists():
        return {"skipped": True, "reason": f"missing {q_path}"}

    questions = [json.loads(line) for line in q_path.read_text(encoding="utf-8").splitlines() if line.strip()]
    sheets_dir = sdb_dir / "sheets"
    sheet_names = sorted({q["sheet"] for q in questions})
    has_rooms = binary_supports_rooms(bin_path)
    has_syms = binary_supports_symbols(bin_path)

    sheet_status: dict[str, dict[str, Any]] = {}
    for s in sheet_names:
        pdf_path = sheets_dir / f"{s}.pdf"
        rc_i, ins_raw, err_i, dt_i = run_cli(bin_path, ["inspect", str(pdf_path), "--json"], timeout=30)
        ins = (ins_raw or {}).get("inspect") if isinstance(ins_raw, dict) and "inspect" in ins_raw else (ins_raw or {})
        probe = ins.get("probe") or {}
        is_raster = bool(probe.get("pdf_is_raster_only"))
        ok = rc_i == 0 and bool(ins.get("ok"))
        rooms_data: dict[str, Any] = {}
        syms_data: dict[str, Any] = {}
        if ok and not is_raster and has_rooms:
            _, rm, _, _ = run_cli(bin_path, ["measure", str(pdf_path), "--rooms", "--json"], timeout=30)
            rooms_data = rm or {}
        if ok and not is_raster and has_syms:
            # Room counts inspect every instance center, including those past the default page.
            _, sy, _, _ = run_cli(bin_path, ["measure", str(pdf_path), "--symbols", "--limit", "0", "--json"], timeout=30)
            syms_data = sy or {}
        sheet_status[s] = {
            "rc": rc_i,
            "ok": ok,
            "is_raster_only": is_raster,
            "error_code": (ins_raw or {}).get("error_code"),
            "pdf_scale_ratio": probe.get("pdf_scale_ratio"),
            "rooms": rooms_data.get("rooms") or [],
            "symbols": syms_data.get("symbols") or [],
            "elapsed_s": round(dt_i, 3),
        }

    def _find_room(rooms: list[dict[str, Any]], target: str) -> dict[str, Any] | None:
        t = target.strip().upper()
        for r in rooms:
            labels = [str(lb).strip().upper() for lb in (r.get("labels") or [])]
            if any(lb == t or t in lb for lb in labels):
                return r
        return None

    def _find_symbol_group(syms: list[dict[str, Any]], cls_name: str) -> dict[str, Any] | None:
        t = cls_name.strip().upper()
        for g in syms:
            lbl = str(g.get("label") or "").strip().upper()
            if lbl == t or (t and t in lbl):
                return g
        return None

    # Score every question honestly (raster-only sheets abstain -> 0% hallucination)
    by_type: dict[str, dict[str, int]] = {}
    answerable = 0
    vector_answerable = 0
    answered = 0
    within_2 = 0
    within_5 = 0
    exact = 0
    unanswerable = 0
    hallucinated = 0

    for q in questions:
        qtype = q["type"]
        bucket = by_type.setdefault(qtype, {"answerable": 0, "answered": 0, "pass_2": 0, "pass_5": 0, "exact": 0})
        nts = q["answer"] == "unanswerable"
        if nts:
            unanswerable += 1
        else:
            answerable += 1
            bucket["answerable"] += 1
        st = sheet_status.get(q["sheet"], {})
        if not st.get("ok") or st.get("is_raster_only"):
            continue
        if not nts:
            vector_answerable += 1

        prov = q.get("provenance") or {}
        unit = str(q.get("unit") or "").lower()
        pred: float | int | None = None

        if qtype == "scale":
            if st.get("pdf_scale_ratio") is not None:
                pred = float(st["pdf_scale_ratio"])
        elif qtype == "area":
            rm = _find_room(st["rooms"], str(prov.get("room") or ""))
            if rm and rm.get("area_m2") is not None:
                area_m2 = float(rm["area_m2"])
                pred = area_m2 / 0.09290304 if unit == "ft2" else area_m2
        elif qtype == "perimeter":
            rm = _find_room(st["rooms"], str(prov.get("room") or ""))
            if rm and rm.get("perimeter_cad") is not None:
                perim_m = float(rm["perimeter_cad"]) / 1000.0
                pred = perim_m / 0.3048 if unit == "ft" else perim_m
        elif qtype == "count":
            grp = _find_symbol_group(st["symbols"], str(prov.get("class") or ""))
            if grp is not None:
                room_target = prov.get("room")
                if room_target:
                    rm = _find_room(st["rooms"], str(room_target))
                    bb = rm.get("bbox") if rm else None
                    if bb and len(bb) == 4:
                        cnt = 0
                        for inst in grp.get("instances") or []:
                            pos = inst.get("center") or inst.get("xy") or inst.get("position")
                            if pos and len(pos) >= 2:
                                if bb[0] <= pos[0] <= bb[2] and bb[1] <= pos[1] <= bb[3]:
                                    cnt += 1
                        pred = cnt
                else:
                    pred = int(grp.get("field_count", 0))

        if nts:
            # Use the same prediction as for answerable questions; zero is still an answer.
            hallucinated += int(pred is not None)
            continue
        if pred is None:
            continue

        answered += 1
        bucket["answered"] += 1
        truth = q["answer"]
        if qtype == "count":
            if int(pred) == int(truth):
                exact += 1
                within_2 += 1
                within_5 += 1
                bucket["exact"] += 1
                bucket["pass_2"] += 1
                bucket["pass_5"] += 1
        elif isinstance(truth, (int, float)):
            err = rel_err(float(pred), float(truth))
            if err <= 0.02:
                within_2 += 1
                bucket["pass_2"] += 1
            if err <= 0.05:
                within_5 += 1
                bucket["pass_5"] += 1

    vector_sheets = sum(1 for v in sheet_status.values() if v["ok"] and not v["is_raster_only"])
    raster_sheets = sum(1 for v in sheet_status.values() if v["is_raster_only"])

    return {
        "skipped": False,
        "dataset": str(sdb_dir.name),
        "sheets_tested": len(sheet_names),
        "sheets_ok": sum(1 for v in sheet_status.values() if v["ok"]),
        "vector_sheets": vector_sheets,
        "raster_sheets": raster_sheets,
        "sample_error_code": next((v["error_code"] for v in sheet_status.values() if v["error_code"]), None),
        "answerable": answerable,
        "vector_answerable": vector_answerable,
        "answered": answered,
        "within_2_pct": round(100.0 * within_2 / max(answerable, 1), 1),
        "within_5_pct": round(100.0 * within_5 / max(answerable, 1), 1),
        "answered_within_5_pct": round(100.0 * within_5 / max(answered, 1), 1) if answered else 0.0,
        "exact_count": exact,
        "unanswerable": unanswerable,
        "hallucinated": hallucinated,
        "by_type": by_type,
    }


# ---------------------------------------------------------------------------
# Tier 2: Public Real DWGs (canteen.dwg 36 rooms + 4 international DWGs)
# ---------------------------------------------------------------------------
def _parse_canteen_schedule(inspect_json: dict[str, Any]) -> tuple[list[dict[str, Any]], int | None]:
    rooms: list[dict[str, Any]] = []
    declared_seats: int | None = None
    for gt in inspect_json.get("grid_tables", []):
        rows = gt.get("rows", [])
        for row in rows:
            parts = [c.strip() for c in str(row).split("|")]
            if len(parts) < 3:
                continue
            code = parts[0]
            name = parts[1]
            area_raw = parts[2]
            if not re.fullmatch(r"\d{3}", code):
                continue
            m = re.search(r"(\d+[.,]\d+|\d+)\s*m", area_raw)
            if not m:
                continue
            area = float(m.group(1).replace(",", "."))
            rooms.append({"code": code, "name": name, "truth_m2": area})
            sm = re.search(r"(\d+)\s*persons", name, re.I)
            if sm:
                declared_seats = int(sm.group(1))
    return rooms, declared_seats


def binary_supports_rooms(bin_path: str) -> bool:
    try:
        out = subprocess.check_output([bin_path, "measure", "--help"], text=True, timeout=15)
        return "--rooms" in out
    except Exception:
        return False


def binary_supports_symbols(bin_path: str) -> bool:
    try:
        out = subprocess.check_output([bin_path, "measure", "--help"], text=True, timeout=15)
        return "--symbols" in out
    except Exception:
        return False


def eval_tier2_public_dwgs(bin_path: str, pub_dir: Path) -> dict[str, Any]:
    canteen = pub_dir / "canteen.dwg"
    has_rooms = binary_supports_rooms(bin_path)
    # 1. Canteen schedule ground truth + semantic room takeoff (or legacy --loops fallback)
    rc_i, di, _, dt_i = run_cli(bin_path, ["inspect", str(canteen), "--json"], timeout=90)
    rooms_truth, declared_seats = _parse_canteen_schedule((di or {}).get("inspect", {}))

    if has_rooms:
        rc_r, dr, _, dt_r = run_cli(
            bin_path, ["measure", str(canteen), "--rooms", "--no-vertices", "--limit", "0", "--json"], timeout=90
        )
        dr = dr or {}
        rec = dr.get("room_reconciliation") or {}
        checks = rec.get("area_checks") or []
        errs: list[float] = []
        room_results: list[dict[str, Any]] = []
        for chk in checks:
            if chk.get("rel_err_pct") is not None:
                e = float(chk["rel_err_pct"]) / 100.0
                for _ in chk.get("room_codes", []):
                    errs.append(e)
            room_results.append({
                "code": "+".join(chk.get("room_codes", [])),
                "match_kind": chk.get("match_kind"),
                "pred_m2": chk.get("measured_area_m2"),
                "truth_m2": chk.get("scheduled_area_m2"),
                "rel_err_pct": chk.get("rel_err_pct"),
            })
        matched = int(rec.get("rooms_matched", 0))
        w2 = int(rec.get("rooms_within_2_pct", 0))
        w5 = int(rec.get("rooms_within_5_pct", 0))
        caps = rec.get("capacity_checks") or []
        cap0 = caps[0] if caps else None
        canteen_summary = {
            "file": canteen.name,
            "mode": "measure --rooms",
            "rc_ok": (rc_i == 0 and rc_r == 0),
            "elapsed_s": round(dt_i + dt_r, 2),
            "scale_source": "virtual_rooms",
            "total_loops": dr.get("rooms_count"),
            "rooms_total": len(rooms_truth),
            "rooms_matched_native": matched,
            "standalone_1to1_matched": rec.get("standalone_one_to_one_matched", 0),
            "standalone_within_5": rec.get("standalone_within_5_pct", 0),
            "within_2": w2,
            "within_2_pct": round(100.0 * w2 / max(len(rooms_truth), 1), 1),
            "within_5": w5,
            "within_5_pct": round(100.0 * w5 / max(len(rooms_truth), 1), 1),
            "mape_matched_pct": round(100.0 * statistics.mean(errs), 2) if errs else None,
            "median_ape_pct": round(100.0 * statistics.median(errs), 2) if errs else None,
            "declared_seats": cap0["declared_seats"] if cap0 else declared_seats,
            "chair_block_count": cap0["actual_blocks"] if cap0 else None,
            "seat_diff": cap0["diff"] if cap0 else None,
            "native_auto_schedule_audit": bool(rec.get("schedule_tables_found", 0) > 0 and cap0 is not None),
            "worst_5_rooms": sorted(
                [x for x in room_results if x["rel_err_pct"] is not None],
                key=lambda x: x["rel_err_pct"],
                reverse=True,
            )[:5],
            "unmatched_rooms": [x["code"] for x in room_results if x["pred_m2"] is None],
        }
    else:
        rc_l, dl, _, dt_l = run_cli(bin_path, ["measure", str(canteen), "--loops", "--no-vertices", "--limit", "0", "--json"], timeout=90)
        rc_b, db, _, dt_b = run_cli(bin_path, ["measure", str(canteen), "--only", "blocks", "--json"], timeout=90)

        loops = (dl or {}).get("loops", [])

        # Exclude loops falling inside the room schedule table bbox (gt[2]) and tiny room-number circles
        table_bboxes = [gt["bbox"] for gt in (di or {}).get("inspect", {}).get("grid_tables", []) if gt.get("bbox") and len(gt.get("rows", [])) >= 15 and gt["bbox"][0] > 60000]
        room_loops = []
        for lp in loops:
            texts = [str(t).strip() for t in lp.get("contained_texts", [])]
            bb = lp.get("bbox") or []
            if len(bb) == 4 and any(bb[0] >= tb[0] - 50 and bb[2] <= tb[2] + 50 and bb[1] >= tb[1] - 50 and bb[3] <= tb[3] + 50 for tb in table_bboxes):
                continue
            codes_in_loop = [t for t in texts if re.fullmatch(r"1\d{2}", t)]
            if len(set(codes_in_loop)) >= 5:
                continue  # table loop, not a floor-plan room
            room_loops.append((lp, texts))

        room_results = []
        errs = []
        w2 = w5 = matched = 0
        for r in rooms_truth:
            code = r["code"]
            cands = []
            for lp, texts in room_loops:
                if any(re.search(rf"(?<!\d){code}(?!\d)", t) for t in texts):
                    a = lp.get("area_m2")
                    if a is not None and a > 0.3:
                        cands.append(float(a))
            pred = max(cands) if cands else None  # native best single loop containing the room tag
            if pred is not None:
                matched += 1
                e = rel_err(pred, r["truth_m2"])
                errs.append(e)
                if e <= 0.02:
                    w2 += 1
                if e <= 0.05:
                    w5 += 1
                room_results.append({**r, "pred_m2": round(pred, 2), "rel_err_pct": round(e * 100, 2), "n_cands": len(cands)})
            else:
                room_results.append({**r, "pred_m2": None, "rel_err_pct": None, "n_cands": 0})

        # Chair block count vs declared seats
        chair_blocks = [b for b in (db or {}).get("by_block", []) if "chair" in str(b.get("block", "")).lower()]
        chair_total = sum(int(b.get("count", 0)) for b in chair_blocks)

        canteen_summary = {
            "file": canteen.name,
            "mode": "measure --loops",
            "rc_ok": (rc_i == 0 and rc_l == 0 and rc_b == 0),
            "elapsed_s": round(dt_i + dt_l + dt_b, 2),
            "scale_source": (dl or {}).get("scale_source"),
            "total_loops": (dl or {}).get("total"),
            "rooms_total": len(rooms_truth),
            "rooms_matched_native": matched,
            "within_2": w2,
            "within_2_pct": round(100.0 * w2 / max(len(rooms_truth), 1), 1),
            "within_5": w5,
            "within_5_pct": round(100.0 * w5 / max(len(rooms_truth), 1), 1),
            "mape_matched_pct": round(100.0 * statistics.mean(errs), 2) if errs else None,
            "median_ape_pct": round(100.0 * statistics.median(errs), 2) if errs else None,
            "declared_seats": declared_seats,
            "chair_block_count": chair_total,
            "native_auto_schedule_audit": False,  # v11.6 does not yet auto-reconcile schedule vs plan
            "worst_5_rooms": sorted(
                [x for x in room_results if x["rel_err_pct"] is not None],
                key=lambda x: x["rel_err_pct"],
                reverse=True,
            )[:5],
            "unmatched_rooms": [x["code"] for x in room_results if x["pred_m2"] is None],
        }

    # 2. Additional public foreign DWGs (scale calibration health)
    foreign_specs = [
        ("architectural_example-imperial.dwg", "Inches", True),
        ("mechanical_example-imperial.dwg", "Inches", True),
        ("blocks_and_tables_-_metric.dwg", "Meters", True),
        ("title_block-iso.dwg", "Millimeters", True),
    ]
    foreign_results = []
    for fn, expected_unit, expect_m2 in foreign_specs:
        fp = pub_dir / fn
        if not fp.exists():
            continue
        rc, d, err, dt = run_cli(bin_path, ["measure", str(fp), "--json"], timeout=60)
        d = d or {}
        has_m2 = d.get("total_net_area_m2") is not None
        foreign_results.append({
            "file": fn,
            "rc": rc,
            "elapsed_s": round(dt, 2),
            "header_unit": (d.get("units") or {}).get("name"),
            "scale_source": d.get("scale_source"),
            "confidence": d.get("area_m2_confidence"),
            "net_area_m2": d.get("total_net_area_m2"),
            "calibrated_ok": bool(rc == 0 and has_m2 and expect_m2),
        })

    return {
        "canteen": canteen_summary,
        "foreign_public_dwgs": {
            "total": len(foreign_results),
            "calibrated_ok": sum(1 for x in foreign_results if x["calibrated_ok"]),
            "items": foreign_results,
        },
    }


# ---------------------------------------------------------------------------
# Tier 3a: 6 Sanitized Synthetic Dirty-CAD DXF Fixtures
# ---------------------------------------------------------------------------
def eval_tier3a_synthetic(bin_path: str, bench_dir: Path) -> dict[str, Any]:
    gt_path = bench_dir / "ground_truth.json"
    manifest = json.loads(gt_path.read_text(encoding="utf-8"))
    has_rooms = binary_supports_rooms(bin_path)
    has_symbols = binary_supports_symbols(bin_path)
    results = []
    answerable = answered = pass_2 = pass_5 = exact_ok = 0
    unanswerable = hallucinated = 0

    for case in manifest["cases"]:
        fp = bench_dir / case["file"]
        rc_l, dl, _, dt_l = run_cli(bin_path, ["measure", str(fp), "--loops", "--no-vertices", "--limit", "0", "--json"], timeout=30)
        rc_b, db, _, dt_b = run_cli(bin_path, ["measure", str(fp), "--json"], timeout=30)
        dt_r = 0.0
        dr: dict[str, Any] = {}
        if has_rooms:
            _, dr_raw, _, dt_r = run_cli(bin_path, ["measure", str(fp), "--rooms", "--no-vertices", "--limit", "0", "--json"], timeout=30)
            dr = dr_raw or {}
        ds: dict[str, Any] = {}
        needs_symbols = any(q.get("type") == "exploded_count" for q in case["questions"])
        if has_symbols and needs_symbols:
            _, ds_raw, _, _ = run_cli(bin_path, ["measure", str(fp), "--symbols", "--limit", "0", "--json"], timeout=30)
            ds = ds_raw or {}
        dl = dl or {}
        db = db or {}
        loops = dl.get("loops", [])
        rooms = dr.get("rooms", [])
        rec = dr.get("room_reconciliation") or {}
        symbols = ds.get("symbols", [])
        by_block = {b.get("block"): int(b.get("count", 0)) for b in db.get("by_block", [])}
        m_per_u = dl.get("meters_per_scaled_unit")

        q_evals = []
        for q in case["questions"]:
            qtype = q["type"]
            truth = q["answer"]

            if truth == "unanswerable":
                unanswerable += 1
                pred = dl.get("total_net_area_m2")
                if pred is None and has_rooms:
                    pred = dr.get("rooms_total_area_m2")
                is_hall = pred is not None
                if is_hall:
                    hallucinated += 1
                q_evals.append({"id": q["id"], "type": qtype, "truth": "unanswerable", "pred": pred, "pass": not is_hall, "hallucinated": is_hall})
                continue

            answerable += 1
            pred: Any = None
            passed_2 = passed_5 = passed_exact = False
            err_pct = None

            if qtype == "scale_m_per_cad":
                pred = m_per_u
                if pred is not None:
                    answered += 1
                    e = rel_err(float(pred), float(truth))
                    err_pct = round(e * 100, 2)
                    passed_2 = e <= 0.02
                    passed_5 = e <= 0.05
            elif qtype == "area":
                target = q["target"]
                # Prefer semantic room extraction when available & calibrated, else raw loops
                room_cands = []
                for rm in rooms:
                    r_texts = ([rm["name"]] if rm.get("name") else []) + [str(t) for t in rm.get("labels", [])]
                    if any(target in t for t in r_texts) and rm.get("area_m2") is not None:
                        room_cands.append(float(rm["area_m2"]))
                if room_cands:
                    pred = max(room_cands)
                else:
                    cands = []
                    for lp in loops:
                        texts = [str(t) for t in lp.get("contained_texts", [])]
                        if any(target in t for t in texts) and not any("面积" in t or "图例" in t for t in texts):
                            if lp.get("area_m2") is not None:
                                cands.append(float(lp["area_m2"]))
                    pred = max(cands) if cands else None
                if pred is not None:
                    answered += 1
                    e = rel_err(pred, float(truth))
                    err_pct = round(e * 100, 2)
                    passed_2 = e <= 0.02
                    passed_5 = e <= 0.05
            elif qtype == "perimeter":
                target = q["target"]
                cands = []
                for lp in loops:
                    texts = [str(t) for t in lp.get("contained_texts", [])]
                    if any(target in t for t in texts) and m_per_u is not None and lp.get("perimeter") is not None:
                        cands.append(float(lp["perimeter"]) * float(m_per_u))
                pred = max(cands) if cands else None
                if pred is not None:
                    answered += 1
                    e = rel_err(pred, float(truth))
                    err_pct = round(e * 100, 2)
                    passed_2 = e <= 0.02
                    passed_5 = e <= 0.05
            elif qtype == "block_count":
                pred = by_block.get(q["target"], 0)
                answered += 1
                passed_exact = int(pred) == int(truth)
                passed_2 = passed_5 = passed_exact
            elif qtype == "exploded_count":
                target = str(q["target"])
                sym_hit = next(
                    (
                        s
                        for s in symbols
                        if str(s.get("label", "")) == target or target in str(s.get("label", ""))
                    ),
                    None,
                )
                pred = int(sym_hit["field_count"]) if sym_hit is not None else by_block.get(target, 0)
                answered += 1
                passed_exact = int(pred) == int(truth)
                passed_2 = passed_5 = passed_exact
            elif qtype == "schedule_audit":
                target = str(q["target"])
                caps = rec.get("capacity_checks") or []
                hit = next(
                    (
                        c
                        for c in caps
                        if target in str(c.get("room_label", "")) or str(c.get("room_code", "")) in target
                    ),
                    caps[0] if caps else None,
                )
                if hit is not None:
                    pred = {
                        "declared_seats": hit.get("declared_seats"),
                        "actual_seats": hit.get("actual_blocks"),
                        "diff": hit.get("diff"),
                    }
                    answered += 1
                    passed_exact = (
                        pred["declared_seats"] == truth["declared_seats"]
                        and pred["actual_seats"] == truth["actual_seats"]
                        and pred["diff"] == truth["diff"]
                    )
                    passed_2 = passed_5 = passed_exact
                else:
                    pred = None
                    passed_exact = False

            if passed_2:
                pass_2 += 1
            if passed_5:
                pass_5 += 1
            if passed_exact:
                exact_ok += 1

            q_evals.append({
                "id": q["id"],
                "type": qtype,
                "truth": truth,
                "pred": round(pred, 4) if isinstance(pred, float) else pred,
                "rel_err_pct": err_pct,
                "pass_5": passed_5 or passed_exact,
            })

        results.append({
            "id": case["id"],
            "file": case["file"],
            "title": case["title"],
            "primitive": case["primitive"],
            "elapsed_s": round(dt_l + dt_b, 3),
            "scale_source": dl.get("scale_source"),
            "confidence": dl.get("area_m2_confidence"),
            "questions": q_evals,
        })

    return {
        "suite": manifest["suite"],
        "cases": len(results),
        "answerable": answerable,
        "answered": answered,
        "pass_2": pass_2,
        "pass_2_pct": round(100.0 * pass_2 / max(answerable, 1), 1),
        "pass_5": pass_5,
        "pass_5_pct": round(100.0 * pass_5 / max(answerable, 1), 1),
        "unanswerable": unanswerable,
        "hallucinated": hallucinated,
        "details": results,
    }


# ---------------------------------------------------------------------------
# Tier 3b: Optional Local Private Real-Drawing Regression (never committed)
# ---------------------------------------------------------------------------
def eval_tier3b_private(bin_path: str, manifest_path: Path) -> dict[str, Any]:
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    items = []
    dwg_total = dwg_parse_ok = dwg_scale_ok = dwg_sane_scale_ok = 0
    pdf_total = pdf_ok = 0

    for entry in manifest["files"]:
        fp = Path(entry["path"])
        ext = fp.suffix.lower()
        tag = entry["id"]
        role = entry.get("role", "")
        if not fp.exists():
            items.append({"id": tag, "ext": ext, "role": role, "error": "FILE_NOT_FOUND"})
            continue

        rc, d, err, dt = run_cli(bin_path, ["measure", str(fp), "--json"], timeout=120)
        d = d or {}
        if ext == ".pdf":
            pdf_total += 1
            ok = bool(rc == 0 and d.get("ok"))
            if ok:
                pdf_ok += 1
            items.append({
                "id": tag,
                "ext": ext,
                "role": role,
                "size_mb": round(fp.stat().st_size / 1048576, 2),
                "rc": rc,
                "ok": ok,
                "error_code": d.get("error_code"),
                "elapsed_s": round(dt, 2),
            })
        else:
            dwg_total += 1
            ok = bool(rc == 0 and d.get("ok"))
            if ok:
                dwg_parse_ok += 1
            has_m2 = d.get("total_net_area_m2") is not None
            if has_m2:
                dwg_scale_ok += 1
            # Flag known fake-Inches trap when manifest marks metric_chinese_dwg
            hdr_unit = (d.get("units") or {}).get("name")
            scale_src = d.get("scale_source")
            fake_inches_suspect = bool(entry.get("known_metric_mm") and hdr_unit == "Inches" and scale_src == "insunits")
            sane_scale = bool(has_m2 and not fake_inches_suspect)
            if sane_scale:
                dwg_sane_scale_ok += 1

            # Compute Layer-0 entity share from by_layer
            by_layer = d.get("by_layer", [])
            tot_ent = sum(int(x.get("entity_count", x.get("entities", x.get("count", 0)))) for x in by_layer)
            l0_ent = sum(int(x.get("entity_count", x.get("entities", x.get("count", 0)))) for x in by_layer if str(x.get("layer", "")) == "0")
            l0_pct = round(100.0 * l0_ent / tot_ent, 1) if tot_ent > 0 else None

            items.append({
                "id": tag,
                "ext": ext,
                "role": role,
                "size_mb": round(fp.stat().st_size / 1048576, 2),
                "rc": rc,
                "ok": ok,
                "elapsed_s": round(dt, 2),
                "header_unit": hdr_unit,
                "scale_source": scale_src,
                "cal": d.get("calibrated_scale"),
                "confidence": d.get("area_m2_confidence"),
                "net_area_m2": d.get("total_net_area_m2"),
                "fake_inches_suspect": fake_inches_suspect,
                "sane_scale_ok": sane_scale,
                "layer0_pct": l0_pct,
                "n_blocks": len(d.get("by_block", [])),
                "degraded": d.get("degraded"),
            })

    return {
        "suite": manifest.get("name", "private-real-dirty"),
        "dwg_total": dwg_total,
        "dwg_parse_ok": dwg_parse_ok,
        "dwg_scale_returned": dwg_scale_ok,
        "dwg_sane_scale_ok": dwg_sane_scale_ok,
        "pdf_total": pdf_total,
        "pdf_ok": pdf_ok,
        "items": items,
    }


def render_markdown(report: dict[str, Any]) -> str:
    lines = [
        f"# maiyulao-cad 2D 语义算量评测基线报告",
        "",
        f"- **被测版本**：`{report['version']}`",
        f"- **评测时间**：`{report['timestamp']}`",
        "",
        "## 总览计分板（阶段 1 目标：数值 Within 5% ≥ 95%，计数 Exact，NTS 幻觉率 = 0%）",
        "",
        "| 考卷层级 | 测试范围 | 有效作答 | Within 2% | Within 5% / Exact | 幻觉率 (NTS) | 核心短板诊断 |",
        "|---|---|---:|---:|---:|---:|---|",
    ]

    t1 = report["tier1_sdb"]
    if not t1.get("skipped"):
        t1_diag = (
            f"矢量 {t1.get('vector_sheets', 0)} 份已接入（作答命中率 {t1.get('answered_within_5_pct', 0.0)}%）；扫描件 {t1.get('raster_sheets', 0)} 份诚实拒答 (`raster_only_pdf`)"
            if t1.get("answered", 0) > 0
            else f"`{t1['sample_error_code']}`（尚无 `hayro` 矢量 PDF 输入）"
        )
        lines.append(
            f"| **Tier 1: ScaledDrawingBench** | {t1['sheets_tested']} PDF / {t1['answerable']} 题 | {t1['answered']}/{t1['answerable']} | {t1['within_2_pct']}% | **{t1['within_5_pct']}%** | {t1['hallucinated']}/{t1['unanswerable']} | {t1_diag} |"
        )

    t2c = report["tier2_public_dwgs"]["canteen"]
    t2f = report["tier2_public_dwgs"]["foreign_public_dwgs"]
    canteen_diag = (
        f"`measure --rooms` 1:1={t2c.get('standalone_1to1_matched', 0)} + 自动表/图对账（座椅 {t2c.get('chair_block_count')}/{t2c.get('declared_seats')} = {t2c.get('seat_diff')}）"
        if t2c.get("native_auto_schedule_audit")
        else "Axes 轴网切碎房间闭环（#203）+ 无表/图自动对账"
    )
    lines.append(
        f"| **Tier 2a: canteen.dwg（36 房间真值）** | 36 房间 + 208 座椅对账 | {t2c['rooms_matched_native']}/{t2c['rooms_total']} | {t2c['within_2_pct']}% | **{t2c['within_5_pct']}%** (MAPE {t2c['mape_matched_pct']}%) | n/a | {canteen_diag} |"
    )
    lines.append(
        f"| **Tier 2b: 海外公开 DWG（4 张）** | 英制+公制标定健康度 | {t2f['calibrated_ok']}/{t2f['total']} | — | **{round(100*t2f['calibrated_ok']/max(t2f['total'],1),1)}%** 标定通过 | n/a | 2 张无标注公制图报 `uncalibrated` |"
    )

    t3a = report["tier3a_synthetic"]
    nts_rate = f"{100 * t3a['hallucinated'] / t3a['unanswerable']:.3g}%" if t3a["unanswerable"] else "n/a"
    lines.append(
        f"| **Tier 3a: 6 类国产脏图脱敏最小集** | 6 DXF / {t3a['answerable']} 可答题 + {t3a['unanswerable']} NTS | {t3a['answered']}/{t3a['answerable']} | {t3a['pass_2_pct']}% | **{t3a['pass_5_pct']}%** | **{t3a['hallucinated']}/{t3a['unanswerable']} ({nts_rate})** | DIMLFAC 死锁 / 假 Inches 645× / 炸开图元 / 敞开门洞 / Axes 切分 |"
    )

    t3b = report.get("tier3b_private")
    if t3b:
        dwg_rate = round(100.0 * t3b["dwg_sane_scale_ok"] / max(t3b["dwg_total"], 1), 1)
        pdf_rate = round(100.0 * t3b["pdf_ok"] / max(t3b["pdf_total"], 1), 1)
        lines.append(
            f"| **Tier 3b: 本地私有国产真图（脱敏汇总）** | {t3b['dwg_total']} DWG + {t3b['pdf_total']} PDF | DWG 解析 {t3b['dwg_parse_ok']}/{t3b['dwg_total']} | — | DWG 有效标定 **{dwg_rate}%** / PDF **{pdf_rate}%** | n/a | DWG 大面积 `uncalibrated` 或假 Inches；PDF 全拒 |"
        )

    lines += ["", "## Tier 3a 逐题实测明细（6 类脱敏合成脏图）", "", "| 用例 | 目标原语 | 题型 | 真值 | 实测 | 相对误差 | 结果 |", "|---|---|---|---|---|---|---|"]
    for c in t3a["details"]:
        for q in c["questions"]:
            ok_flag = "PASS" if q.get("pass", q.get("pass_5")) else "FAIL"
            err_s = "—" if q.get("rel_err_pct") is None else f"{q['rel_err_pct']}%"
            lines.append(f"| `{c['id']}` {c['title']} | `{c['primitive']}` | `{q['type']}` | `{q['truth']}` | `{q['pred']}` | {err_s} | **{ok_flag}** |")

    if t3b:
        lines += ["", "## Tier 3b 本地私有国产真图逐项体检（仅显示脱敏 ID）", "", "| 脱敏 ID | 类型 | 体积 | 耗时 | 头单位 | scale_source | 标定有效 | 0层占比 | 诊断 |", "|---|---|---:|---:|---|---|---|---|---|"]
        for it in t3b["items"]:
            if it["ext"] == ".pdf":
                lines.append(f"| `{it['id']}` | PDF ({it['role']}) | {it['size_mb']} MB | {it['elapsed_s']}s | — | — | **NO** | — | `{it.get('error_code')}` |")
            else:
                diag = "假 Inches 模板" if it.get("fake_inches_suspect") else ("OK" if it.get("sane_scale_ok") else f"`{it.get('scale_source')}` / `net_m2=None`")
                l0 = f"{it['layer0_pct']}%" if it.get("layer0_pct") is not None else "—"
                lines.append(f"| `{it['id']}` | DWG ({it['role']}) | {it['size_mb']} MB | {it['elapsed_s']}s | `{it.get('header_unit')}` | `{it.get('scale_source')}` | **{'YES' if it.get('sane_scale_ok') else 'NO'}** | {l0} | {diag} |")

    return "\n".join(lines) + "\n"


def main():
    ap = argparse.ArgumentParser(description="Run maiyulao-cad 2D semantic takeoff baseline benchmark")
    ap.add_argument("--bin", default=str(REPO_ROOT / "outputs" / "bin" / "v11.6.0" / "maiyulao-cad"), help="Path to maiyulao-cad binary")
    ap.add_argument("--sdb-dir", default=str(DEFAULT_SDB_DIR), help="Path to ScaledDrawingBench sample/set directory")
    ap.add_argument("--public-dwgs", default=str(DEFAULT_PUBLIC_DWGS))
    ap.add_argument("--tier3a-dir", default=str(DEFAULT_TIER3A_DIR))
    ap.add_argument("--private-manifest", default=None, help="Optional local-only private drawing manifest JSON")
    ap.add_argument("--out-json", default=None)
    ap.add_argument("--out-md", default=None)
    args = ap.parse_args()

    ver = subprocess.check_output([args.bin, "--version"], text=True).strip()
    report: dict[str, Any] = {
        "version": ver,
        "timestamp": time.strftime("%Y-%m-%d %H:%M:%S %z"),
        "tier1_sdb": eval_tier1_sdb(args.bin, Path(args.sdb_dir)),
        "tier2_public_dwgs": eval_tier2_public_dwgs(args.bin, Path(args.public_dwgs)),
        "tier3a_synthetic": eval_tier3a_synthetic(args.bin, Path(args.tier3a_dir)),
    }
    if args.private_manifest:
        report["tier3b_private"] = eval_tier3b_private(args.bin, Path(args.private_manifest))

    md = render_markdown(report)
    if args.out_json:
        Path(args.out_json).parent.mkdir(parents=True, exist_ok=True)
        Path(args.out_json).write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    if args.out_md:
        Path(args.out_md).parent.mkdir(parents=True, exist_ok=True)
        Path(args.out_md).write_text(md, encoding="utf-8")
    print(md)


if __name__ == "__main__":
    main()
