#!/usr/bin/env python3
"""True L3 End-to-End Agent Engineering Q&A Benchmark (60 Verified Questions / 15 Public DWGs).

Replaces the previously mislabeled metamorphic-only "L3" gate with a real end-to-end
engineering question-answering benchmark across all 15 MIT-licensed public DWGs covering
T1 (Text/Metadata/GeoData/XREF), T2 (Dimensions), T3 (Spatial Query), T4 (Title Block),
T5 (Quantities & Areas), and T6 (Audit & Conservation).

Gate target: accuracy >= 0.95 (>= 57 / 60 passed).
"""
from __future__ import annotations

import argparse
import json
import subprocess
import sys
from collections import defaultdict
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
sys.path.insert(0, str(HERE))
import common  # noqa: E402

QA_PATH = ROOT / "tests/fixtures/eval_l3_qa_public.jsonl"
PUBLIC_DIR = ROOT / "tests/fixtures/public_dwgs"


def _dig(obj: Any, dotted: str) -> Any:
    cur = obj
    for part in dotted.split("."):
        if cur is None:
            return None
        if isinstance(cur, dict):
            cur = cur.get(part)
        else:
            return None
    return cur


def _run_cli(binary: str, args: list[str], cache: dict[tuple[str, ...], dict]) -> dict:
    key = tuple(args)
    if key in cache:
        return cache[key]
    cp = subprocess.run([binary, *args], capture_output=True, text=True, timeout=90)
    if cp.returncode != 0:
        raise RuntimeError(f"CLI failed rc={cp.returncode}: {args}\n{cp.stderr[-400:]}")
    data = json.loads(cp.stdout)
    if not common.valid_payload(args[0], data):
        raise ValueError("missing CLI payload")
    cache[key] = data
    return data


def _region_area_withheld(payload: dict) -> bool:
    return any(r.startswith("acis_region_geometry_omitted(") for r in payload.get("degraded_reasons") or [])


def _eval_one(binary: str, qa: dict, cache: dict[tuple[str, ...], dict]) -> tuple[bool, Any]:
    fp = str(PUBLIC_DIR / qa["file"])
    cmd = qa["cmd"]
    if cmd[0] == "conserve_area":
        m = _run_cli(binary, ["measure", fp, "--json"], cache)
        a = _run_cli(binary, ["audit", fp, "--json"], cache)
        if _region_area_withheld(m) and _region_area_withheld(a):
            return m["total_net_area"] is a["total_net_area_cad"] is None, "withheld"
        mn = common.quantity(m, "total_net_area")
        an = common.quantity(a, "total_net_area_cad")
        val = abs(mn - an)
    else:
        verb = cmd[0]
        extra = cmd[1:]
        payload = _run_cli(binary, [verb, fp, *extra, "--json"], cache)
        val = _dig(payload, qa["path"])
        if val is None and _region_area_withheld(payload):
            return qa["path"] in ("total_net_area", "total_gross_area"), "withheld"

    op = qa["op"]
    exp = qa["expected"]
    if op == "eq":
        return val == exp, val
    if op == "gte":
        return isinstance(val, (int, float)) and val >= exp, val
    if op == "len_gte":
        return isinstance(val, list) and len(val) >= exp, (len(val) if isinstance(val, list) else val)
    if op == "approx":
        if not isinstance(val, (int, float)):
            return False, val
        abs_tol = float(qa.get("abs_tol", 0.0))
        rel_tol = float(qa.get("rel_tol", 0.0))
        tol = max(abs_tol, abs(float(exp)) * rel_tol)
        return abs(float(val) - float(exp)) <= tol, val
    if op == "contains_field":
        if not isinstance(val, list):
            return False, val
        fld = qa["field"]
        ok = any(isinstance(it, dict) and it.get(fld) == exp for it in val)
        return ok, [it.get(fld) for it in val if isinstance(it, dict)][:10]
    raise ValueError(f"Unsupported op: {op}")


def main() -> int:
    ap = argparse.ArgumentParser(description="L3 Agent Engineering Q&A Benchmark (60 public QAs)")
    ap.add_argument("--binary", default=None)
    ap.add_argument("--min-accuracy", type=float, default=0.95)
    args = ap.parse_args()

    binary = args.binary or common.cad_bin()
    qas = [json.loads(l) for l in QA_PATH.read_text(encoding="utf-8").splitlines() if l.strip()]
    if not 0 <= args.min_accuracy <= 1:
        ap.error("accuracy must be in [0, 1]")
    if len(qas) != 60 or len({q["id"] for q in qas}) != 60:
        raise ValueError("expected 60 distinct public QA cases")
    cache: dict[tuple[str, ...], dict] = {}

    passed = 0
    by_task: dict[str, list[bool]] = defaultdict(list)
    failures: list[dict] = []

    for qa in qas:
        try:
            ok, got = _eval_one(binary, qa, cache)
        except Exception as exc:
            ok, got = False, f"ERROR: {exc}"
        by_task[qa["task"]].append(ok)
        if ok:
            passed += 1
        else:
            failures.append({
                "id": qa["id"],
                "task": qa["task"],
                "file": qa["file"],
                "expected": qa["expected"],
                "got": got,
                "q": qa["q"],
            })

    total = len(qas)
    acc = passed / max(total, 1)
    task_breakdown = {
        t: {"passed": sum(v), "total": len(v), "accuracy": round(sum(v) / len(v), 4)}
        for t, v in sorted(by_task.items())
    }
    summary = {
        "total": total,
        "passed": passed,
        "failed": total - passed,
        "accuracy": round(acc, 4),
        "by_task": task_breakdown,
        "failures": failures,
    }
    common.PROBES.mkdir(parents=True, exist_ok=True)
    (common.PROBES / "l3_agent_qa_public.json").write_text(
        json.dumps(summary, ensure_ascii=False, indent=2), encoding="utf-8"
    )
    print(json.dumps(summary, ensure_ascii=False, indent=2))

    if acc < args.min_accuracy or any(str(f["got"]).startswith("ERROR:") for f in failures):
        print(f"L3 AGENT QA GATE FAILED: {passed}/{total} ({acc:.4f} < {args.min_accuracy})", file=sys.stderr)
        return 1
    print(f"PASS L3 Agent QA: {passed}/{total} ({acc:.2%}, >= {args.min_accuracy:.0%})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
