#!/usr/bin/env python3
"""One-shot eval runner (eval-only).

  --quick  : public fixtures only (CI-safe, no private data): crafted inputs, geometry traits,
             determinism, pagination, metamorphic (translate/scale)
  --set S  : additionally run determinism/pagination/formats/metamorphic/takeoff on a private list
             $CADPEEK_EVAL_DATA/S.txt (local only)

Writes a compact aggregate summary to <out>/probes/summary_<set>.json (no file paths inside).
"""
import argparse, json, os, subprocess, sys, time
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import common  # noqa: E402

PY = sys.executable


def step(name, argv, env=None):
    t0 = time.time()
    r = subprocess.run([PY, *argv], cwd=common.REPO, env={**os.environ, **(env or {})}, capture_output=True, text=True)
    ok = r.returncode == 0
    print(f"[{'ok' if ok else 'FAIL'}] {name} ({time.time() - t0:.0f}s)")
    if not ok:
        print(r.stderr[-1500:])
    return ok


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--quick", action="store_true")
    ap.add_argument("--set", default=None)
    a = ap.parse_args()
    eval_data_dir = Path(os.environ.get("CADPEEK_EVAL_DATA", Path.home() / ".config" / "cadpeek-eval"))
    dev_dj = eval_data_dir / "dev_disjoint.txt"
    hold_dj = eval_data_dir / "holdout_disjoint.txt"
    selected_set = a.set
    # Default private split resolution prefers the verified zero-overlap disjoint lists (`P1-E`).
    if selected_set == "dev" and dev_dj.is_file():
        selected_set = "dev_disjoint"
    elif selected_set == "holdout" and hold_dj.is_file():
        selected_set = "holdout_disjoint"
    elif selected_set is None and not a.quick and dev_dj.is_file():
        selected_set = "dev_disjoint"
    sets = ["public"] + ([selected_set] if selected_set else [])
    ok = True
    # Verify dev/holdout split disjointness automatically when local disjoint lists exist
    if dev_dj.is_file() and hold_dj.is_file():
        ok &= step(
            "split_disjoint",
            [str(HERE / "verify_split_disjoint.py"), "--splits", str(dev_dj), str(hold_dj), "--hash"],
        )
    ok &= step("crafted", [str(HERE / "libprobes.py"), "crafted"])
    ok &= step("geometry traits", [str(HERE / "geomprobes.py")])
    ok &= step("T4 titleblock", [str(HERE / "t4_titleblock_eval.py"), *(["--quick"] if a.quick else ["--set", selected_set or "dev"])])
    ok &= step("T5 quantities", [str(HERE / "t5_quantities_eval.py"), "--set", "public", *(["--quick"] if a.quick else [])])
    ok &= step("T6 revision diff", [str(HERE / "t6_diff_eval.py")])
    ok &= step("L3 agent QA", [str(HERE / "l3_agent_qa_eval.py")])
    for s in sets:
        env = {"EVAL_SET": s}
        for probe in ["determinism", "paginate", "formats", "metamorphic", "takeoff"]:
            if s == "public" and probe in ("formats", "takeoff") and not common.DXF_CACHE.exists():
                continue  # needs the ODA DXF cache produced by scripts/oracle_eval.py
            ok &= step(f"{probe}[{s}]", [str(HERE / "probes.py"), probe], env)
    summarize(sets)
    sys.exit(0 if ok else 1)


def summarize(sets):
    P = common.PROBES
    out = {}
    for s in sets:
        d = {}
        f = P / f"determinism_{s}.jsonl"
        if f.exists():
            rows = [json.loads(l) for l in open(f)]
            d["determinism_identical"] = sum(1 for r in rows for k in ("inspect", "query_text", "measure", "audit") if r.get(k) == "identical")
            d["determinism_total"] = sum(1 for r in rows for k in ("inspect", "query_text", "measure", "audit") if k in r)
        f = P / f"paginate_{s}.jsonl"
        if f.exists():
            rows = [json.loads(l) for l in open(f) if '"error"' not in l]
            d["paginate_lossless"] = sum(1 for r in rows if r["same_multiset"])
            d["texts_total_consistent"] = sum(1 for r in rows if r["inspect_texts_total"] == r["full_total"])
            d["paginate_total"] = len(rows)
        f = P / f"metamorphic_{s}.jsonl"
        if f.exists():
            rows = [json.loads(l) for l in open(f)]
            for kind in ("translate", "scale2", "rot30"):
                cs = [r["checks"].get(kind) for r in rows if r.get("checks", {}).get(kind) and not r["checks"][kind].get("untransformable") and "error" not in r["checks"][kind]]
                d[f"metamorphic_{kind}_clean"] = len(cs)
                d[f"metamorphic_{kind}_semantic_changes"] = sum(1 for c in cs if any(k.endswith("_diff") for k in c))
        out[s] = d
    f = P / "crafted.jsonl"
    if f.exists():
        rows = [json.loads(l) for l in open(f)]
        out["crafted"] = {r["case"]: sorted({str(v["rc"]) for k, v in r.items() if isinstance(v, dict) and "rc" in v}) for r in rows}
    f = P / "geom_traits.jsonl"
    if f.exists():
        rows = [json.loads(l) for l in open(f)]
        area = [r for r in rows if "expected_net" in r]
        out["net_area_cases_ok"] = sum(1 for r in area if all(r["ok"].values()))
        out["net_area_cases_total"] = len(area)
        clamp = [r for r in rows if r.get("case", "").startswith("pdf_clamp")]
        if clamp:
            out["clamp_slope"] = {k: clamp[0].get(k) for k in ("jpg_slope", "pdf_slope")}
    (P / f"summary_{'_'.join(sets)}.json").write_text(json.dumps(out, ensure_ascii=False, indent=1))
    print(json.dumps(out, ensure_ascii=False, indent=1)[:3000])


if __name__ == "__main__":
    main()
