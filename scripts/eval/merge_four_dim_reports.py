#!/usr/bin/env python3
"""Merge sharded `four_dim_gate.py` JSON reports into one canonical report.

Used by `.github/workflows/nightly.yml` after fanning out the 5 dimensions
(`draw`, `render`, `takeoff`, `pdf-dwg`, `perf`) across parallel matrix runners
so each shard stays well below the 45-minute timeout while `ratchet_propose.py`
still receives a single complete, provenance-verified ledger JSON.
"""
from __future__ import annotations

import argparse
import json
import sys
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))

from four_dim_gate import ALL_DIMS, evaluate_ratchet, read_limits

_COMPAT_ENV_KEYS = ("commit", "corpus_sha", "profile", "runner_class")


def merge_reports(
    reports: list[dict[str, Any]],
    *,
    expected_dims: tuple[str, ...] = ALL_DIMS,
    baseline_path: Path | None = None,
) -> tuple[dict[str, Any], list[str]]:
    """Combine shard reports, returning `(merged_report, errors)` without mutating inputs."""
    errors: list[str] = []
    if not reports:
        return {}, ["no shard reports supplied"]

    ref_mode = reports[0].get("mode")
    ref_env = reports[0].get("env") if isinstance(reports[0].get("env"), dict) else {}
    merged_dims: dict[str, dict[str, Any]] = {}
    shard_wall_s: dict[str, float] = {}
    referees: set[str] = set()
    peak_rss_samples: list[float] = []
    corpus_selected = 0
    tier_breakdown: dict[str, Any] = {}

    for idx, rep in enumerate(reports):
        if rep.get("mode") != ref_mode:
            errors.append(f"shard[{idx}]: mode mismatch ({rep.get('mode')!r} != {ref_mode!r})")
        env = rep.get("env") if isinstance(rep.get("env"), dict) else {}
        for key in _COMPAT_ENV_KEYS:
            if env.get(key) != ref_env.get(key):
                errors.append(f"shard[{idx}]: env.{key} mismatch ({env.get(key)!r} != {ref_env.get(key)!r})")

        referees.update(str(r) for r in (rep.get("active_referees") or ()))
        corpus_selected = max(corpus_selected, int(rep.get("corpus_selected") or 0))
        if not tier_breakdown and isinstance(rep.get("tier_breakdown"), dict):
            tier_breakdown = dict(rep["tier_breakdown"])
        rss = env.get("peak_rss_mb")
        if isinstance(rss, (int, float)) and rss >= 0:
            peak_rss_samples.append(float(rss))

        dims = rep.get("dimensions") or {}
        if not isinstance(dims, dict) or not dims:
            errors.append(f"shard[{idx}]: missing dimensions")
            continue
        rep_elapsed = float(rep.get("elapsed_s") or env.get("wall_s") or 0.0)
        for dim_name, dim_body in dims.items():
            if dim_name in merged_dims:
                errors.append(f"duplicate dimension: {dim_name}")
                continue
            merged_dims[dim_name] = dim_body
            dim_s = dim_body.get("elapsed_s")
            shard_wall_s[dim_name] = round(
                float(dim_s) if isinstance(dim_s, (int, float)) else (rep_elapsed / max(len(dims), 1)),
                2,
            )

    missing = [d for d in expected_dims if d not in merged_dims]
    if missing:
        errors.append(f"missing expected dimension(s): {', '.join(missing)}")

    floors, ceilings = read_limits(baseline_path) if baseline_path else ({}, {})
    ordered_dims = {d: merged_dims[d] for d in expected_dims if d in merged_dims}
    for d in sorted(merged_dims):
        if d not in ordered_dims:
            ordered_dims[d] = merged_dims[d]
    ratchet_ok, verdicts = evaluate_ratchet(ordered_dims, floors, ceilings)

    total_wall_s = round(sum(shard_wall_s.values()), 2)
    critical_wall_s = round(max(shard_wall_s.values()), 2) if shard_wall_s else 0.0
    merged_env = dict(ref_env)
    merged_env["wall_s"] = total_wall_s
    merged_env["critical_path_wall_s"] = critical_wall_s
    merged_env["shard_wall_s"] = {d: shard_wall_s[d] for d in ordered_dims if d in shard_wall_s}
    merged_env["peak_rss_mb"] = round(max(peak_rss_samples), 2) if peak_rss_samples else None

    overall_ok = (not errors) and ratchet_ok
    report = {
        "ok": overall_ok,
        "mode": ref_mode,
        "elapsed_s": total_wall_s,
        "env": merged_env,
        "corpus_selected": corpus_selected,
        "tier_breakdown": tier_breakdown,
        "active_referees": sorted(referees),
        "ratchet_verdicts": verdicts,
        "dimensions": ordered_dims,
    }
    return report, errors


def _load_shard_files(input_dir: Path) -> list[dict[str, Any]]:
    loaded: list[dict[str, Any]] = []
    for path in sorted(input_dir.rglob("*.json")):
        data = json.loads(path.read_text(encoding="utf-8"))
        if isinstance(data, dict) and isinstance(data.get("dimensions"), dict):
            loaded.append(data)
    return loaded


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--inputs", type=Path, required=True, help="Directory holding shard JSON files")
    ap.add_argument(
        "--expected-dims",
        default=",".join(ALL_DIMS),
        help="Comma-separated dimension list required for a complete merge",
    )
    ap.add_argument("--baseline", type=Path, default=None, help="Optional baseline JSON for ratchet check")
    ap.add_argument("--out", type=Path, required=True, help="Output merged report JSON path")
    return ap.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    ns = parse_args(argv)
    expected = tuple(d.strip() for d in ns.expected_dims.split(",") if d.strip())
    shards = _load_shard_files(ns.inputs)
    try:
        merged, errors = merge_reports(shards, expected_dims=expected, baseline_path=ns.baseline)
    except (OSError, KeyError, TypeError, ValueError) as exc:
        print(f"ERROR: failed to merge reports: {exc}", file=sys.stderr)
        return 2

    if merged:
        ns.out.parent.mkdir(parents=True, exist_ok=True)
        ns.out.write_text(json.dumps(merged, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")

    wall = merged.get("env", {}).get("shard_wall_s") or {}
    if wall:
        detail = ", ".join(f"{k}={v}s" for k, v in wall.items())
        print(
            f"Merged {len(shards)} shard(s): total_s={merged.get('elapsed_s')} "
            f"critical_s={merged['env'].get('critical_path_wall_s')} ({detail})"
        )
    if errors:
        for err in errors:
            print(f"ERROR: {err}", file=sys.stderr)
        return 1
    if not merged.get("ok"):
        failed = [d for d, v in (merged.get("ratchet_verdicts") or {}).items() if not v.get("ok")]
        print(f"ERROR: merged 4-dim gate failed in dimension(s): {', '.join(failed)}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
