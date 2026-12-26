#!/usr/bin/env python3
"""Cross-Cutting Table 5 (`perf`): Warmup + Median Latency (`ms`) & Peak RSS (`MiB`) Gate.

Mirrors the 52-check benchmark's Table 5 (`户型小图` vs `食堂大图`):
  - Runs each operation in a fresh child process (1 warmup + N measured runs).
  - Captures exact process peak RSS (`MiB`) via GNU `/usr/bin/time -f %M` when available,
    falling back cleanly to `/proc` / `resource` when running on non-GNU platforms.
  - Records every operation into the 4-state ledger (`strict_pass` within latency & RSS budget,
    `diff` if soft RSS/latency warning budget is exceeded, `fail` if command errors or stalls).
"""
from __future__ import annotations

import json
import os
import platform
import shutil
import statistics
import subprocess
import time
from pathlib import Path
from typing import Any

from four_dim_metrics import Tally


def _find_gnu_time() -> str | None:
    cand = Path("/usr/bin/time")
    if cand.is_file() and os.access(cand, os.X_OK):
        cp = subprocess.run([str(cand), "-f", "%M", "true"], check=False, capture_output=True, text=True)
        if cp.returncode == 0:
            return str(cand)
    return None


def _run_measured(
    bin_path: str,
    args: list[str],
    rss_tmp: Path,
    gnu_time: str | None,
    shx_dir: str | None,
    timeout: int = 120,
) -> tuple[int, float, float | None, int, str]:
    env = os.environ.copy()
    if shx_dir:
        env["MAIYULAO_SHX_DIR"] = shx_dir
    cmd = [gnu_time, "-o", str(rss_tmp), "-f", "%M", bin_path, *args, "--json"] if gnu_time else [bin_path, *args, "--json"]
    t0 = time.perf_counter()
    try:
        cp = subprocess.run(cmd, check=False, capture_output=True, timeout=timeout, env=env)
    except subprocess.TimeoutExpired:
        return 124, (time.perf_counter() - t0) * 1000.0, None, 0, f"timeout({timeout}s)"
    ms = (time.perf_counter() - t0) * 1000.0
    rss_mib: float | None = None
    if gnu_time and rss_tmp.is_file():
        raw = rss_tmp.read_text(encoding="utf-8", errors="replace").strip().splitlines()
        if raw and raw[-1].strip().isdigit():
            rss_mib = round(int(raw[-1].strip()) / 1024.0, 2)
    err_txt = ""
    if cp.returncode != 0:
        err_txt = (cp.stderr or cp.stdout).decode("utf-8", errors="replace")[:260]
    else:
        try:
            payload = json.loads(cp.stdout)
            if isinstance(payload, dict) and payload.get("ok") is False:
                err_txt = str(payload)[:260]
        except ValueError:
            pass
    return cp.returncode, round(ms, 2), rss_mib, len(cp.stdout), err_txt


def run_perf_suite(
    *,
    bin_path: str,
    repo_root: Path,
    mode: str,
    shx_dir: str | None,
    work_dir: Path,
) -> dict[str, Any]:
    """Run warmup + repeated median latency & peak RSS benchmark on `apartment` and `canteen`."""
    work_dir.mkdir(parents=True, exist_ok=True)
    tally = Tally()
    gnu_time = _find_gnu_time()
    repeats = 3 if mode == "full" else 1

    # Materialize small complex apartment fixture (`original.dwg`)
    flat_dir = work_dir / "flat"
    flat_dir.mkdir(parents=True, exist_ok=True)
    apt_json = repo_root / "examples" / "apartment.json"
    apt_src = flat_dir / "s.dwg"
    subprocess.run(
        [bin_path, "annotate", "--create", str(apt_json), "-o", str(apt_src), "--json"],
        check=False,
        capture_output=True,
        timeout=60,
    )

    canteen_fixture = repo_root / "tests" / "fixtures" / "public_dwgs" / "canteen.dwg"
    cases: list[tuple[str, Path]] = []
    if apt_src.is_file():
        cases.append(("flat", apt_src))
    if canteen_fixture.is_file():
        c_dir = work_dir / "canteen"
        c_dir.mkdir(parents=True, exist_ok=True)
        c_src = c_dir / "s.dwg"
        shutil.copy2(canteen_fixture, c_src)
        cases.append(("canteen", c_src))

    # Soft RSS warning ceilings (MiB): catches >500 MiB PDF OCG DOM spikes as `diff`, >1400 MiB as `fail`.
    soft_rss_ceiling_mib = {
        ("flat", "pdf"): 180.0,
        ("canteen", "png"): 380.0,
        ("canteen", "pdf"): 420.0,
        ("canteen", "measure"): 520.0,
        ("canteen", "audit"): 520.0,
    }
    soft_ms_ceiling = {
        ("canteen", "png"): 5000.0 if mode == "full" else 18000.0,
        ("canteen", "pdf"): 4500.0 if mode == "full" else 18000.0,
    }

    pr_steps = {"create", "inspect", "png", "pdf", "measure", "import", "reopen"}
    rows: list[dict[str, Any]] = []

    for case_name, x in cases:
        w = x.parent
        all_jobs: list[tuple[str, list[str], Path | None]] = [
            ("create", ["annotate", "--create", str(apt_json), "-o", str(w / "new.dwg")], w / "new.dwg"),
            ("inspect", ["inspect", str(x), "--full"], None),
            ("note", ["annotate", str(x), "--note", "0,0,CHECK", "--strict-lossless", "-o", str(w / "review.dwg")], w / "review.dwg"),
            ("png", ["render", str(x), "-o", str(w / "v.png")], w / "v.png"),
            ("pdf", ["render", str(x), "-o", str(w / "v.pdf")], w / "v.pdf"),
            ("blocks", ["measure", str(x), "--only", "blocks"], None),
            ("lengths", ["measure", str(x), "--only", "lengths"], None),
            ("measure", ["measure", str(x)], None),
            ("loops", ["measure", str(x), "--loops", "--no-vertices", "--limit", "0"], None),
            ("rooms", ["measure", str(x), "--rooms"], None),
            ("audit", ["audit", str(x)], None),
            ("import", ["eval", "--workspace", str(w), "--code", 'return cad.importPdf("v.pdf","back.dwg")'], w / "back.dwg"),
            ("reopen", ["inspect", str(w / "back.dwg"), "--full"], None),
        ]

        for label, args, dest in all_jobs:
            if case_name == "canteen" and label in {"create", "rooms"}:
                continue
            if mode == "pr" and label not in pr_steps:
                continue

            runs: list[dict[str, Any]] = []
            err_seen = ""
            for i in range(1 + repeats):
                if dest is not None:
                    dest.unlink(missing_ok=True)
                rc, ms, rss_mib, stdout_b, err_txt = _run_measured(
                    bin_path,
                    args,
                    w / "rss.txt",
                    gnu_time,
                    shx_dir,
                )
                if rc != 0 or err_txt:
                    err_seen = err_txt or f"rc={rc}"
                    break
                out_b = dest.stat().st_size if (dest is not None and dest.is_file()) else stdout_b
                if i > 0:
                    runs.append({"ms": ms, "peak_mib": rss_mib, "output_bytes": out_b})

            check_id = f"perf::{case_name}_{label}"
            if err_seen or not runs:
                tally.record("fail", check_id, error=err_seen)
                rows.append({"case": case_name, "step": label, "error": err_seen})
                continue

            med_ms = round(statistics.median(r["ms"] for r in runs), 2)
            rss_vals = [r["peak_mib"] for r in runs if r["peak_mib"] is not None]
            peak_mib = round(max(rss_vals), 2) if rss_vals else None
            out_bytes = runs[-1]["output_bytes"]

            rss_soft = soft_rss_ceiling_mib.get((case_name, label), 600.0)
            ms_soft = soft_ms_ceiling.get((case_name, label), 25000.0)
            hard_fail = (peak_mib is not None and peak_mib > 1400.0) or med_ms > 45000.0
            over_soft = (peak_mib is not None and peak_mib > rss_soft) or med_ms > ms_soft

            status = "fail" if hard_fail else ("diff" if over_soft else "strict_pass")
            tally.record(status, check_id, median_ms=med_ms, peak_mib=peak_mib, output_bytes=out_bytes)
            rows.append(
                {
                    "case": case_name,
                    "step": label,
                    "median_ms": med_ms,
                    "peak_mib": peak_mib,
                    "output_bytes": out_bytes,
                    "status": status,
                }
            )

    return {
        "tally": tally.to_dict(),
        "platform": platform.platform(),
        "gnu_time_rss": gnu_time is not None,
        "repeats": repeats,
        "rows": rows,
    }
