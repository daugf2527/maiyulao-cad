#!/usr/bin/env python3
"""Re-score and summarize an agent A/B run from raw transcripts (eval-only, never shipped).

Scoring is recomputed from the saved raw stream (``raw/<task>#<rep>.jsonl``) and agent artifacts
(``artifacts/<task>#<rep>/``) with the current parser, grader and bypass rules, so a scoring fix never
requires re-running models. Applies the decision rule pre-registered in README.md.

    python3 scripts/eval/agent_ab/analyze_ab.py <ab_root> [--json out.json]

``ab_root`` holds one directory per (model, arm, bank): ``<model>-<arm>-<bank stem>/``.
"""
from __future__ import annotations

import argparse
import json
import random
import statistics
import sys
from collections import defaultdict
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import agent_task_eval as ate  # noqa: E402

BANKS = {p.stem: p for p in (ate.ROOT / "tests" / "fixtures").glob("eval_agent*_tasks.jsonl")}
ARMS = (ate.ARM, ate.CODE_ARM, ate.COMPILER_ARM)


def rescore_dir(run_dir: Path) -> list[dict]:
    model, rest = run_dir.name.split("-", 1)
    arm = next(a for a in sorted(ARMS, key=len, reverse=True) if rest.startswith(a + "-"))
    bank = rest[len(arm) + 1:]
    tasks = {t["id"]: t for t in ate.load_tasks(BANKS[bank], "dev", None)}
    rows = []
    for line in (run_dir / "runs.jsonl").read_text(encoding="utf-8").splitlines():
        old = json.loads(line)
        task = tasks[old["task_id"]]
        raw = run_dir / "raw" / f"{old['task_id']}#{old['rep']}.jsonl"
        if raw.is_file() and raw.stat().st_size:
            lines = raw.read_text(encoding="utf-8").splitlines()
            first = json.loads(lines[0]) if lines and lines[0].strip() else {}
            fn = ate.parse_pi_stream if first.get("type") == "session" else ate.parse_stream
            try:
                parsed = fn(lines, arm=arm)
            except ValueError:
                parsed = None
        else:
            parsed = None
        if parsed is None:  # timeout or unparsable: keep the recorded (incomplete) verdict
            row = dict(old, model=model, arm=arm, bank=bank, rescored=False)
        else:
            workspace = run_dir / "artifacts" / f"{old['task_id']}#{old['rep']}"
            ok = ate.grade(task, ate.extract_answer(parsed["final_text"]), workspace)
            row = ate.score_run(task, parsed, ok, 2_000_000, rep=old["rep"], model=model, arm=arm)
            row.update(bank=bank, rescored=True, answer_ok=ok, error=old.get("error"),
                       infra_error=ate.is_infra_failure(parsed, old.get("error")))
        row["category"] = task.get("task")
        rows.append(row)
    return rows


def bootstrap(per_task: dict[str, float], n: int = 4000, seed: int = 20261221) -> list[float]:
    vals = list(per_task.values())
    rng = random.Random(seed)
    means = sorted(statistics.fmean(rng.choice(vals) for _ in vals) for _ in range(n))
    return [round(means[int(0.025 * n)], 4), round(means[int(0.975 * n)], 4)]


def summarize(rows: list[dict]) -> dict:
    infra = [r for r in rows if r.get("infra_error")]
    rows = [r for r in rows if not r.get("infra_error")]  # provider never served these runs
    per_task: dict[str, list[float]] = defaultdict(list)
    for r in rows:
        per_task[r["task_id"]].append(1.0 if r["correct"] else 0.0)
    rates = {k: statistics.fmean(v) for k, v in per_task.items()}
    measured = [r for r in rows if r.get("input_tokens") is not None]
    mean = lambda xs: round(statistics.fmean(xs), 1) if xs else None  # noqa: E731
    return {
        "runs": len(rows),
        "tasks": len(rates),
        "accuracy": round(statistics.fmean(rates.values()), 4) if rates else None,
        "ci95": bootstrap(rates) if rates else None,
        "tokens_cumulative_mean": mean([r["input_tokens"] + r["output_tokens"] for r in measured]),
        "peak_context_mean": mean([r["peak_context_tokens"] for r in measured if r.get("peak_context_tokens")]),
        "tool_calls_mean": mean([len(r["tool_calls"]) for r in rows]),
        "error_calls_mean": mean([r["is_error_calls"] for r in rows]),
        "bypass_runs": sum(1 for r in rows if r.get("bypass_calls")),
        "incomplete_runs": sum(1 for r in rows if not r["completed"]),
        "infra_error_runs_excluded": len(infra),
        "cost_usd": round(sum(r.get("cost_usd") or 0 for r in rows), 2),
        "per_task": rates,
    }


def decide(mcp: dict, code: dict) -> dict:
    """Pre-registered rule (README.md): +10pp with non-overlapping CIs, or no worse and >=50% fewer tokens."""
    if mcp["accuracy"] is None or code["accuracy"] is None:
        return {"passes": None, "note": "no task scored in both arms yet"}
    d_acc = code["accuracy"] - mcp["accuracy"]
    disjoint = code["ci95"][0] > mcp["ci95"][1]
    tok_ratio = (code["tokens_cumulative_mean"] / mcp["tokens_cumulative_mean"]
                 if mcp["tokens_cumulative_mean"] else None)
    rule1 = d_acc >= 0.10 and disjoint
    rule2 = code["accuracy"] >= mcp["accuracy"] and tok_ratio is not None and tok_ratio <= 0.5
    return {"accuracy_delta": round(d_acc, 4), "ci_disjoint": disjoint,
            "token_ratio_code_over_mcp": round(tok_ratio, 3) if tok_ratio else None,
            "rule1_accuracy": rule1, "rule2_tokens": rule2, "passes": rule1 or rule2}


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("root", type=Path)
    ap.add_argument("--json", type=Path, default=None)
    args = ap.parse_args()
    rows = [r for d in sorted(args.root.iterdir()) if d.is_dir() and (d / "runs.jsonl").exists()
            for r in rescore_dir(d)]
    report: dict = {"by_model_arm": {}, "decision": {}, "by_category": {}}
    for model in sorted({r["model"] for r in rows}):
        for arm in ARMS:
            sel = [r for r in rows if r["model"] == model and r["arm"] == arm]
            if sel:
                report["by_model_arm"][f"{model}/{arm}"] = summarize(sel)
        base = report["by_model_arm"].get(f"{model}/{ate.ARM}")
        for cand_arm in (ate.CODE_ARM, ate.COMPILER_ARM):
            cand = report["by_model_arm"].get(f"{model}/{cand_arm}")
            if base and cand:
                common = sorted(set(base["per_task"]) & set(cand["per_task"]))
                sa = summarize([r for r in rows if r["model"] == model and r["arm"] == ate.ARM and r["task_id"] in common])
                sb = summarize([r for r in rows if r["model"] == model and r["arm"] == cand_arm and r["task_id"] in common])
                verdict = dict(decide(sa, sb), tasks_compared=len(common))
                report["decision"][f"{model}/{cand_arm}_vs_{ate.ARM}"] = verdict
                if cand_arm == ate.CODE_ARM:
                    report["decision"][model] = verdict
        code_arm_sum = report["by_model_arm"].get(f"{model}/{ate.CODE_ARM}")
        comp_arm_sum = report["by_model_arm"].get(f"{model}/{ate.COMPILER_ARM}")
        if code_arm_sum and comp_arm_sum:
            common = sorted(set(code_arm_sum["per_task"]) & set(comp_arm_sum["per_task"]))
            sa = summarize([r for r in rows if r["model"] == model and r["arm"] == ate.CODE_ARM and r["task_id"] in common])
            sb = summarize([r for r in rows if r["model"] == model and r["arm"] == ate.COMPILER_ARM and r["task_id"] in common])
            report["decision"][f"{model}/{ate.COMPILER_ARM}_vs_{ate.CODE_ARM}"] = dict(decide(sa, sb), tasks_compared=len(common))
        for arm in ARMS:
            cats = defaultdict(list)
            for r in rows:
                if r["model"] == model and r["arm"] == arm:
                    cats[r["category"]].append(1.0 if r["correct"] else 0.0)
            if cats:
                report["by_category"][f"{model}/{arm}"] = {c: round(statistics.fmean(v), 3) for c, v in sorted(cats.items())}
    printable = {k: {kk: vv for kk, vv in v.items() if kk != "per_task"} for k, v in report["by_model_arm"].items()}
    print(json.dumps({"by_model_arm": printable, "decision": report["decision"],
                      "by_category": report["by_category"]}, ensure_ascii=False, indent=2))
    if args.json:
        args.json.write_text(json.dumps({"report": report, "rows": rows}, ensure_ascii=False, indent=2), encoding="utf-8")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
