#!/usr/bin/env python3
"""Propose monotonic ratchet & capability-graduation updates from a 4-dim report.

Safety invariants (never silently overwrite main baselines):
  - Refuses to compare reports when `corpus_sha` differs from the baseline.
  - Refuses to tighten baselines when any dimension has `fail > 0` or regresses
    below `ratchet_floors` / above `ratchet_ceilings`.
  - Compares and tightens `perf_budgets` (`wall_s`, `peak_rss_mb`) only when both
    baseline and report share the same `profile == "release"` and `runner_class`.
  - Tracks `capability_backlog.json` entries across runs and graduates an item
    only after `graduate_streak` consecutive clean runs where it is absent from
    that dimension's `non_pass_samples` (and only when `non_pass_samples` exists).
"""
from __future__ import annotations

import argparse
import json
import os
import platform
import subprocess
import sys
from pathlib import Path
from typing import Any

DEFAULT_GRADUATE_STREAK = 3
DEFAULT_PERF_IMPROVE_RATIO = 0.10


def _detect_profile(bin_path: str, explicit: str | None) -> str:
    if explicit:
        return explicit
    norm = bin_path.replace("\\", "/")
    for tag in ("release", "ci", "debug"):
        if f"/target/{tag}/" in norm:
            return tag
    return "unknown"


def _detect_ram_gib() -> float | None:
    meminfo = Path("/proc/meminfo")
    if not meminfo.is_file():
        return None
    for line in meminfo.read_text(encoding="utf-8", errors="ignore").splitlines():
        if line.startswith("MemTotal:"):
            parts = line.split()
            if len(parts) >= 2 and parts[1].isdigit():
                return round(int(parts[1]) / (1024 * 1024), 2)
    return None


def _git_head(cwd: Path) -> str | None:
    try:
        cp = subprocess.run(
            ["git", "-C", str(cwd), "rev-parse", "HEAD"],
            check=False,
            capture_output=True,
            text=True,
            timeout=5,
        )
    except (OSError, subprocess.SubprocessError):
        return None
    sha = cp.stdout.strip()
    return sha if cp.returncode == 0 and len(sha) >= 7 else None


def _extract_peak_rss_mb(dimensions: dict[str, dict[str, Any]]) -> float | None:
    perf = dimensions.get("perf")
    if not isinstance(perf, dict):
        return None
    samples: list[float] = []
    for row in perf.get("records") or perf.get("cases") or ():
        if not isinstance(row, dict):
            continue
        for key in ("peak_rss_mb", "rss_mb", "max_rss_mb"):
            val = row.get(key)
            if isinstance(val, (int, float)) and val >= 0:
                samples.append(float(val))
    return round(max(samples), 2) if samples else None


def _detect_corpus_sha(roots: list[Path], explicit: str | None) -> str | None:
    if explicit:
        return explicit
    for root in roots:
        for candidate in (root, root.parent):
            if (candidate / ".git").exists():
                sha = _git_head(candidate)
                if sha:
                    return sha
    return None


def build_run_envelope(
    *,
    bin_path: str,
    roots: list[Path],
    repo_root: Path,
    jobs: int,
    elapsed_s: float,
    dimensions: dict[str, dict[str, Any]],
    profile: str | None = None,
    runner_class: str | None = None,
    corpus_sha: str | None = None,
) -> dict[str, Any]:
    libc_name, libc_ver = platform.libc_ver()
    resolved_runner = runner_class or os.environ.get("CAD_RUNNER_CLASS")
    if not resolved_runner:
        resolved_runner = "github-hosted" if os.environ.get("GITHUB_ACTIONS") == "true" else "local"
    commit = os.environ.get("GITHUB_SHA") or _git_head(repo_root)
    return {
        "commit": commit,
        "profile": _detect_profile(bin_path, profile),
        "runner_class": resolved_runner,
        "cpu_count": os.cpu_count(),
        "ram_gib": _detect_ram_gib(),
        "os": f"{platform.system().lower()}-{platform.release()}",
        "glibc": libc_ver if libc_name == "glibc" and libc_ver else None,
        "corpus_sha": _detect_corpus_sha(roots, corpus_sha or os.environ.get("CAD_CORPUS_SHA")),
        "jobs": jobs,
        "wall_s": round(elapsed_s, 2),
        "peak_rss_mb": _extract_peak_rss_mb(dimensions),
    }


def _load_json(path: Path) -> dict[str, Any]:
    data = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(data, dict):
        raise ValueError(f"{path}: expected JSON object")
    return data


def _check_envelope_compat(
    report: dict[str, Any],
    baseline: dict[str, Any],
) -> tuple[bool, bool, str]:
    """Return (corpus_ok, perf_comparable, reason)."""
    r_env = report.get("env") if isinstance(report.get("env"), dict) else {}
    b_env = baseline.get("env") if isinstance(baseline.get("env"), dict) else {}

    b_sha = baseline.get("corpus_sha") or b_env.get("corpus_sha")
    r_sha = r_env.get("corpus_sha")
    if b_sha and r_sha and b_sha != r_sha:
        return False, False, f"corpus_sha mismatch: report={r_sha} != baseline={b_sha}"
    if b_sha and not r_sha:
        return False, False, f"corpus_sha missing in report (baseline={b_sha})"

    b_profile = b_env.get("profile")
    r_profile = r_env.get("profile")
    b_runner = b_env.get("runner_class")
    r_runner = r_env.get("runner_class")
    perf_ok = (
        r_profile == "release"
        and b_profile == "release"
        and bool(b_runner)
        and r_runner == b_runner
    )
    reason = ""
    if not perf_ok:
        reason = (
            f"perf budget skipped (profile={r_profile}/{b_profile}, "
            f"runner={r_runner}/{b_runner}; requires matching release + runner_class)"
        )
    return True, perf_ok, reason


def _evaluate_dimensions(
    dimensions: dict[str, Any],
    floors: dict[str, int],
    ceilings: dict[str, dict[str, int]],
) -> tuple[list[str], dict[str, int], dict[str, dict[str, int]], list[str]]:
    regressions: list[str] = []
    new_floors = dict(floors)
    new_ceilings = {d: dict(v) for d, v in ceilings.items()}
    improvements: list[str] = []

    for dim, row in sorted(dimensions.items()):
        tally = row.get("tally") or {}
        strict_pass = int(tally.get("strict_pass", 0))
        diff = int(tally.get("diff", 0))
        refused = int(tally.get("refused", 0))
        fail = int(tally.get("fail", 0))

        if fail > 0:
            regressions.append(f"{dim}: fail={fail}")
        old_floor = int(floors.get(dim, 0))
        if strict_pass < old_floor:
            regressions.append(f"{dim}: strict_pass={strict_pass} < floor={old_floor}")
        old_ceil = ceilings.get(dim)
        if isinstance(old_ceil, dict):
            if diff > int(old_ceil.get("diff", diff)):
                regressions.append(f"{dim}: diff={diff} > ceiling={old_ceil['diff']}")
            if refused > int(old_ceil.get("refused", refused)):
                regressions.append(f"{dim}: refused={refused} > ceiling={old_ceil['refused']}")

        if strict_pass > old_floor:
            new_floors[dim] = strict_pass
            improvements.append(f"{dim}: strict_pass floor {old_floor} -> {strict_pass}")
        if isinstance(old_ceil, dict):
            cur = new_ceilings[dim]
            if diff < int(cur["diff"]):
                improvements.append(f"{dim}: diff ceiling {cur['diff']} -> {diff}")
                cur["diff"] = diff
            if refused < int(cur["refused"]):
                improvements.append(f"{dim}: refused ceiling {cur['refused']} -> {refused}")
                cur["refused"] = refused
        else:
            new_ceilings[dim] = {"diff": diff, "refused": refused}
            if dim not in floors:
                new_floors[dim] = strict_pass
                improvements.append(
                    f"{dim}: added baseline (floor={strict_pass}, diff<={diff}, refused<={refused})"
                )

    return regressions, new_floors, new_ceilings, improvements


def _update_perf_budgets(
    report_env: dict[str, Any],
    old_budgets: dict[str, Any],
    *,
    improve_ratio: float,
) -> tuple[dict[str, Any], list[str], list[str]]:
    new_budgets = dict(old_budgets)
    improvements: list[str] = []
    warnings: list[str] = []
    for key in ("wall_s", "peak_rss_mb"):
        obs = report_env.get(key)
        base = old_budgets.get(key)
        if not isinstance(obs, (int, float)) or obs <= 0:
            continue
        if not isinstance(base, (int, float)) or base <= 0:
            new_budgets[key] = round(float(obs), 2)
            improvements.append(f"perf_budgets.{key}: initialized to {new_budgets[key]}")
            continue
        if obs > base:
            warnings.append(f"perf_budgets.{key}: {obs} > {base}")
        elif obs <= base * (1.0 - improve_ratio):
            new_val = round(float(obs), 2)
            new_budgets[key] = new_val
            improvements.append(f"perf_budgets.{key}: {base} -> {new_val}")
    return new_budgets, improvements, warnings


def _update_backlog(
    dimensions: dict[str, Any],
    backlog: dict[str, Any],
    *,
    commit: str | None,
    graduate_streak: int,
) -> tuple[dict[str, Any], list[str], list[str]]:
    items_raw = backlog.get("items") if isinstance(backlog.get("items"), list) else []
    by_key: dict[tuple[str, str], dict[str, Any]] = {}
    for entry in items_raw:
        if isinstance(entry, dict) and entry.get("dim") and entry.get("id"):
            by_key[(str(entry["dim"]), str(entry["id"]))] = dict(entry)

    # Track only dimensions that explicitly publish `non_pass_samples`.
    non_pass_by_dim: dict[str, dict[str, str]] = {}
    for dim, row in dimensions.items():
        tally = row.get("tally") or {}
        if "non_pass_samples" not in tally:
            continue
        samples = tally.get("non_pass_samples") or []
        dim_map: dict[str, str] = {}
        for s in samples:
            if isinstance(s, dict) and s.get("id"):
                dim_map[str(s["id"])] = str(s.get("status", "diff"))
        non_pass_by_dim[dim] = dim_map

    added: list[str] = []
    graduated: list[str] = []
    kept: list[dict[str, Any]] = []

    for dim, dim_map in sorted(non_pass_by_dim.items()):
        for case_id, status in sorted(dim_map.items()):
            key = (dim, case_id)
            if key in by_key:
                by_key[key]["status"] = status
                by_key[key]["streak_pass"] = 0
                if commit:
                    by_key[key]["last_seen_commit"] = commit
            else:
                by_key[key] = {
                    "dim": dim,
                    "id": case_id,
                    "status": status,
                    "first_seen_commit": commit,
                    "last_seen_commit": commit,
                    "streak_pass": 0,
                }
                added.append(f"{dim}/{case_id} ({status})")

    for key in sorted(by_key):
        entry = by_key[key]
        dim, case_id = key
        if dim in non_pass_by_dim and case_id not in non_pass_by_dim[dim]:
            streak = int(entry.get("streak_pass", 0)) + 1
            entry["streak_pass"] = streak
            if streak >= graduate_streak:
                graduated.append(f"{dim}/{case_id} (streak={streak})")
                continue
        kept.append(entry)

    out_backlog = {
        "schema": int(backlog.get("schema", 1)),
        "graduate_streak": graduate_streak,
        "items": kept,
    }
    return out_backlog, added, graduated


def propose_update(
    report: dict[str, Any],
    baseline: dict[str, Any],
    backlog: dict[str, Any] | None = None,
    *,
    graduate_streak: int = DEFAULT_GRADUATE_STREAK,
    improve_ratio: float = DEFAULT_PERF_IMPROVE_RATIO,
) -> dict[str, Any]:
    """Compute a deterministic baseline & backlog proposal without mutating inputs."""
    if report.get("partial") is True:
        return {
            "status": "partial",
            "reason": "report is partial/incomplete; skipping ratchet proposal",
            "changed": False,
        }
    corpus_ok, perf_ok, env_note = _check_envelope_compat(report, baseline)
    if not corpus_ok:
        return {
            "status": "incompatible",
            "reason": env_note,
            "changed": False,
        }

    dimensions = report.get("dimensions") or {}
    floors = baseline.get("ratchet_floors") or {}
    ceilings = baseline.get("ratchet_ceilings") or {}
    regressions, new_floors, new_ceilings, dim_improvements = _evaluate_dimensions(
        dimensions, floors, ceilings
    )

    if regressions:
        return {
            "status": "regressed",
            "regressions": regressions,
            "changed": False,
        }

    report_env = report.get("env") if isinstance(report.get("env"), dict) else {}
    perf_improvements: list[str] = []
    perf_warnings: list[str] = []
    new_budgets = dict(baseline.get("perf_budgets") or {})
    if perf_ok:
        new_budgets, perf_improvements, perf_warnings = _update_perf_budgets(
            report_env, new_budgets, improve_ratio=improve_ratio
        )

    out_baseline = dict(baseline)
    out_baseline["ratchet_floors"] = new_floors
    out_baseline["ratchet_ceilings"] = new_ceilings
    if new_budgets:
        out_baseline["perf_budgets"] = new_budgets
    if report_env.get("corpus_sha") and not out_baseline.get("corpus_sha"):
        out_baseline["corpus_sha"] = report_env["corpus_sha"]

    added: list[str] = []
    graduated: list[str] = []
    out_backlog = None
    if backlog is not None:
        out_backlog, added, graduated = _update_backlog(
            dimensions,
            backlog,
            commit=report_env.get("commit"),
            graduate_streak=graduate_streak,
        )

    changed = bool(dim_improvements or perf_improvements or added or graduated)
    return {
        "status": "propose" if changed else "unchanged",
        "changed": changed,
        "env_note": env_note,
        "dim_improvements": dim_improvements,
        "perf_improvements": perf_improvements,
        "perf_warnings": perf_warnings,
        "backlog_added": added,
        "backlog_graduated": graduated,
        "candidate_baseline": out_baseline,
        "candidate_backlog": out_backlog,
    }


def render_summary_md(proposal: dict[str, Any]) -> str:
    status = proposal["status"]
    lines = [f"## Nightly Ratchet Proposal (`{status}`)"]
    if status == "incompatible":
        lines.append(f"- Refused: {proposal['reason']}")
        return "\n".join(lines) + "\n"
    if status == "regressed":
        lines.append("- Refused due to regressions:")
        lines.extend(f"  - {r}" for r in proposal["regressions"])
        return "\n".join(lines) + "\n"
    if proposal.get("env_note"):
        lines.append(f"- Note: {proposal['env_note']}")
    for title, key in (
        ("Baseline Tightening", "dim_improvements"),
        ("Performance Budgets Tightened", "perf_improvements"),
        ("Performance Warnings (not tightened)", "perf_warnings"),
        ("Graduated from Capability Backlog", "backlog_graduated"),
        ("Added to Capability Backlog", "backlog_added"),
    ):
        vals = proposal.get(key) or []
        if vals:
            lines.append(f"\n### {title}")
            lines.extend(f"- {v}" for v in vals)
    if not proposal.get("changed"):
        lines.append("- No ratchet or backlog updates proposed.")
    return "\n".join(lines) + "\n"


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--report", required=True, help="Input four_dim report JSON")
    ap.add_argument("--baseline", required=True, help="Current baseline JSON")
    ap.add_argument("--backlog", default=None, help="Optional capability_backlog.json")
    ap.add_argument("--out-baseline", default=None, help="Optional output path for candidate baseline JSON")
    ap.add_argument("--out-backlog", default=None, help="Optional output path for candidate backlog JSON")
    ap.add_argument("--summary-md", default=None, help="Optional output path for PR summary Markdown")
    ap.add_argument("--graduate-streak", type=int, default=DEFAULT_GRADUATE_STREAK)
    ap.add_argument("--improve-ratio", type=float, default=DEFAULT_PERF_IMPROVE_RATIO)
    return ap.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    ns = parse_args(argv)
    try:
        report = _load_json(Path(ns.report))
        baseline = _load_json(Path(ns.baseline))
        backlog = _load_json(Path(ns.backlog)) if ns.backlog else None
    except (OSError, ValueError) as exc:
        print(f"ERROR: {exc}", file=sys.stderr)
        return 2

    proposal = propose_update(
        report,
        baseline,
        backlog,
        graduate_streak=ns.graduate_streak,
        improve_ratio=ns.improve_ratio,
    )
    summary = render_summary_md(proposal)
    print(summary, end="")

    if ns.summary_md:
        Path(ns.summary_md).write_text(summary, encoding="utf-8")
    if proposal["status"] == "incompatible":
        return 2
    if proposal["status"] == "regressed":
        return 1
    if ns.out_baseline and proposal["changed"]:
        Path(ns.out_baseline).write_text(
            json.dumps(proposal["candidate_baseline"], indent=2, ensure_ascii=False) + "\n",
            encoding="utf-8",
        )
    if ns.out_backlog and proposal["candidate_backlog"] is not None and proposal["changed"]:
        Path(ns.out_backlog).write_text(
            json.dumps(proposal["candidate_backlog"], indent=2, ensure_ascii=False) + "\n",
            encoding="utf-8",
        )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
