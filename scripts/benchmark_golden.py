#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""Stratified real-DWG golden benchmark harness for maiyulao-cad.

Scans a directory tree of .dwg/.dxf files, stratifies a representative sample across
DWG format versions (AC1014..AC1032) and file sizes (small/medium/large/mega), runs
cold + warm inspect, search, audit, stats, and self-diff checks, tracks peak RSS
memory & timings, and writes structured JSON + Markdown reports.
"""

from __future__ import annotations

import argparse
import json
import os
import resource
import sys
import tempfile
import time
from collections import defaultdict
from pathlib import Path
from typing import Any

from cadpeek import (
    audit_drawing,
    clear_doc_cache,
    diff_drawings,
    inspect_cad,
    search_cad,
    stats_drawing,
)
from cadpeek.xrefs import probe_dwg_header


def _peak_rss_mb() -> float:
    # ru_maxrss is in KiB on Linux
    return round(resource.getrusage(resource.RUSAGE_SELF).ru_maxrss / 1024.0, 1)


def _discover_stratified(root: Path, sample_n: int, must_include: list[Path]) -> list[dict[str, Any]]:
    all_files: list[dict[str, Any]] = []
    seen: set[Path] = set()
    for p in sorted(root.rglob("*")):
        if not p.is_file() or p.suffix.lower() not in (".dwg", ".dxf"):
            continue
        rp = p.resolve()
        if rp in seen:
            continue
        seen.add(rp)
        sz = rp.stat().st_size
        if sz == 0:
            continue
        probe = probe_dwg_header(rp)
        ver = probe.get("version_code") or rp.suffix.lower()
        all_files.append({"path": rp, "size_bytes": sz, "version": ver, "probe": probe})

    selected: list[dict[str, Any]] = []
    sel_paths: set[Path] = set()

    for mp in must_include:
        rp = mp.expanduser().resolve()
        if rp.is_file() and rp not in sel_paths:
            probe = probe_dwg_header(rp)
            selected.append({
                "path": rp,
                "size_bytes": rp.stat().st_size,
                "version": probe.get("version_code") or rp.suffix.lower(),
                "probe": probe,
            })
            sel_paths.add(rp)

    by_ver: dict[str, list[dict[str, Any]]] = defaultdict(list)
    for item in all_files:
        if item["path"] not in sel_paths:
            by_ver[item["version"]].append(item)

    # Sort each version bucket by size and pick small/median/large round-robin
    buckets: dict[str, list[dict[str, Any]]] = {}
    for ver, items in sorted(by_ver.items()):
        items.sort(key=lambda d: d["size_bytes"])
        n = len(items)
        # Interleave quantiles: median, smallest, largest, quartiles...
        order: list[int] = []
        if n > 0:
            order.append(n // 2)
        if n > 1:
            order.append(0)
        if n > 2:
            order.append(n - 1)
        for i in range(n):
            if i not in order:
                order.append(i)
        buckets[ver] = [items[i] for i in order]

    ver_keys = sorted(buckets.keys())
    while len(selected) < sample_n and ver_keys:
        next_keys = []
        for ver in ver_keys:
            if len(selected) >= sample_n:
                break
            if buckets[ver]:
                selected.append(buckets[ver].pop(0))
            if buckets[ver]:
                next_keys.append(ver)
        ver_keys = next_keys

    return selected[:sample_n]


def _bench_one(item: dict[str, Any], cache_dir: Path, run_heavy: bool = True) -> dict[str, Any]:
    p: Path = item["path"]
    rec: dict[str, Any] = {
        "file": p.name,
        "path": str(p),
        "size_mb": round(item["size_bytes"] / (1024 * 1024), 2),
        "version": item["version"],
        "tianzheng": bool(item["probe"].get("tianzheng_suspected")),
        "ok": True,
        "errors": [],
        "timings_s": {},
        "metrics": {},
    }

    # 1. Cold inspect (no preview reuse, fresh SQLite write)
    clear_doc_cache()
    t0 = time.perf_counter()
    try:
        info = inspect_cad(p, use_cache=False, cache_dir=cache_dir)
        rec["timings_s"]["inspect_cold"] = round(time.perf_counter() - t0, 3)
        geom = info.get("geometry") or {}
        rec["metrics"].update({
            "layout": info.get("active_layout"),
            "visible_entities": geom.get("visible_entities", 0),
            "texts": info.get("text_count", 0),
            "dims": info.get("dimension_count", 0),
            "tables": len(info.get("tables") or []),
            "frames": len(info.get("frames_detected") or []),
            "ucs_deg": info.get("ucs_rotation_straightened_deg", 0.0),
            "preview_kb": round(Path(info["preview_jpg"]).stat().st_size / 1024.0, 1)
            if info.get("preview_jpg") and Path(info["preview_jpg"]).is_file() else 0.0,
        })
    except Exception as exc:
        rec["ok"] = False
        rec["errors"].append(f"inspect_cold: {exc}")
        return rec

    # 2. Warm inspect (SQLite cache hit)
    t0 = time.perf_counter()
    try:
        inspect_cad(p, use_cache=True, no_preview=True, cache_dir=cache_dir)
        rec["timings_s"]["inspect_warm"] = round(time.perf_counter() - t0, 3)
    except Exception as exc:
        rec["ok"] = False
        rec["errors"].append(f"inspect_warm: {exc}")

    # 3. Search (SQLite regex)
    t0 = time.perf_counter()
    try:
        sres = search_cad(p, r"[\u4e00-\u9fff0-9]{2,}", cache_dir=cache_dir)
        rec["timings_s"]["search"] = round(time.perf_counter() - t0, 3)
        rec["metrics"]["search_hits"] = len(sres.get("text_hits") or [])
    except Exception as exc:
        rec["ok"] = False
        rec["errors"].append(f"search: {exc}")

    vis = int(rec["metrics"].get("visible_entities") or 0)
    if not run_heavy or vis > 150000:
        rec["metrics"]["heavy_skipped"] = vis > 150000
        rec["metrics"]["peak_rss_mb"] = _peak_rss_mb()
        return rec

    # 4. Audit (Phase 3)
    t0 = time.perf_counter()
    try:
        ares = audit_drawing(p, cache_dir=cache_dir)
        rec["timings_s"]["audit"] = round(time.perf_counter() - t0, 3)
        rec["metrics"]["dim_anomalies"] = len((ares.get("dimensions") or {}).get("suspects") or [])
        rec["metrics"]["leader_bindings"] = len((ares.get("semantic_graph") or {}).get("leader_bindings") or [])
        rec["metrics"]["area_checks"] = len((ares.get("closed_loops") or {}).get("area_cross_checks") or [])
    except Exception as exc:
        rec["ok"] = False
        rec["errors"].append(f"audit: {exc}")

    # 5. Stats (Phase 4)
    t0 = time.perf_counter()
    try:
        stres = stats_drawing(p, cache_dir=cache_dir)
        rec["timings_s"]["stats"] = round(time.perf_counter() - t0, 3)
        rec["metrics"]["unique_blocks"] = (stres.get("summary") or {}).get("unique_blocks", 0)
    except Exception as exc:
        rec["ok"] = False
        rec["errors"].append(f"stats: {exc}")

    # 6. Self-diff sanity check (must produce 0 added/removed/modified)
    t0 = time.perf_counter()
    try:
        dres = diff_drawings(p, p, cache_dir=cache_dir)
        rec["timings_s"]["diff_self"] = round(time.perf_counter() - t0, 3)
        dsum = dres.get("counts") or {}
        if dsum.get("added", 0) != 0 or dsum.get("removed", 0) != 0 or dsum.get("modified", 0) != 0:
            rec["ok"] = False
            rec["errors"].append(f"diff_self non-zero: {dsum}")
    except Exception as exc:
        rec["ok"] = False
        rec["errors"].append(f"diff_self: {exc}")

    rec["metrics"]["peak_rss_mb"] = _peak_rss_mb()
    return rec


def _render_markdown(report: dict[str, Any]) -> str:
    s = report["summary"]
    lines = [
        "# Maiyulao CAD (maiyulao-cad) Golden Real-DWG Benchmark",
        "",
        f"- **Root**: `{report['root']}`",
        f"- **Sampled Drawings**: {s['total']} ({s['passed']}/{s['total']} passed, {s['pass_rate_pct']}%)",
        f"- **Versions Covered**: {', '.join(f'{k} ({v})' for k, v in sorted(s['versions'].items()))}",
        f"- **Median Timings**: cold inspect `{s['median_inspect_cold_s']}s` · warm inspect `{s['median_inspect_warm_s']}s` · search `{s['median_search_s']}s` · audit `{s['median_audit_s']}s` · stats `{s['median_stats_s']}s`",
        f"- **Peak RSS**: `{s['peak_rss_mb']} MB`",
        "",
        "| # | Drawing | Ver | MB | Ents | Cold(s) | Warm(s) | Search(s) | Audit(s) | Stats(s) | Diff(s) | Preview(KB) | Status |",
        "|---:|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|",
    ]
    for i, r in enumerate(report["results"], start=1):
        t = r["timings_s"]
        m = r["metrics"]
        st = "PASS" if r["ok"] else f"FAIL ({'; '.join(r['errors'])[:60]})"
        lines.append(
            f"| {i} | {r['file'][:34]} | {r['version']} | {r['size_mb']:.2f} | {m.get('visible_entities', 0)} "
            f"| {t.get('inspect_cold', '-')} | {t.get('inspect_warm', '-')} | {t.get('search', '-')} "
            f"| {t.get('audit', '-')} | {t.get('stats', '-')} | {t.get('diff_self', '-')} "
            f"| {m.get('preview_kb', '-')} | {st} |"
        )
    return "\n".join(lines) + "\n"


def _median(vals: list[float]) -> float | None:
    if not vals:
        return None
    sv = sorted(vals)
    m = len(sv) // 2
    return round(sv[m] if len(sv) % 2 else (sv[m - 1] + sv[m]) / 2.0, 3)


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Run stratified real-DWG golden benchmark for cadpeek.")
    ap.add_argument("--root", required=True, help="Root directory containing .dwg/.dxf drawings")
    ap.add_argument("--sample", type=int, default=20, help="Number of drawings to benchmark (default: 20)")
    ap.add_argument("--include", action="append", default=[], help="Extra specific DWG/DXF paths to always include")
    ap.add_argument("--cache-dir", default=None, help="Cache directory (reuses existing converted DXFs if present)")
    ap.add_argument("--out-json", default=None, help="Path to write JSON benchmark report")
    ap.add_argument("--out-md", default=None, help="Path to write Markdown summary table")
    args = ap.parse_args(argv)

    root = Path(args.root).expanduser().resolve()
    if not root.exists():
        print(f"Root does not exist: {root}", file=sys.stderr)
        return 2

    cdir = Path(args.cache_dir).expanduser().resolve() if args.cache_dir else Path(tempfile.mkdtemp(prefix="cadpeek_bench_"))
    cdir.mkdir(parents=True, exist_ok=True)

    selected = _discover_stratified(root, args.sample, [Path(x) for x in args.include])
    print(f"[benchmark_golden] Selected {len(selected)} drawings from {root}", flush=True)

    results = []
    for idx, item in enumerate(selected, start=1):
        print(f"  [{idx:02d}/{len(selected):02d}] {item['version']} ({item['size_bytes']/1e6:.2f} MB) {item['path'].name} ...", flush=True)
        res = _bench_one(item, cdir)
        results.append(res)
        status = "PASS" if res["ok"] else f"FAIL: {res['errors']}"
        print(f"         -> {status} | cold={res['timings_s'].get('inspect_cold')}s warm={res['timings_s'].get('inspect_warm')}s", flush=True)

    passed = sum(1 for r in results if r["ok"])
    ver_counts: dict[str, int] = defaultdict(int)
    for r in results:
        ver_counts[r["version"]] += 1

    report = {
        "root": str(root),
        "cache_dir": str(cdir),
        "summary": {
            "total": len(results),
            "passed": passed,
            "failed": len(results) - passed,
            "pass_rate_pct": round(100.0 * passed / max(1, len(results)), 1),
            "versions": dict(ver_counts),
            "median_inspect_cold_s": _median([r["timings_s"]["inspect_cold"] for r in results if "inspect_cold" in r["timings_s"]]),
            "median_inspect_warm_s": _median([r["timings_s"]["inspect_warm"] for r in results if "inspect_warm" in r["timings_s"]]),
            "median_search_s": _median([r["timings_s"]["search"] for r in results if "search" in r["timings_s"]]),
            "median_audit_s": _median([r["timings_s"]["audit"] for r in results if "audit" in r["timings_s"]]),
            "median_stats_s": _median([r["timings_s"]["stats"] for r in results if "stats" in r["timings_s"]]),
            "peak_rss_mb": _peak_rss_mb(),
        },
        "results": results,
    }

    md = _render_markdown(report)
    if args.out_json:
        Path(args.out_json).parent.mkdir(parents=True, exist_ok=True)
        Path(args.out_json).write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    if args.out_md:
        Path(args.out_md).parent.mkdir(parents=True, exist_ok=True)
        Path(args.out_md).write_text(md, encoding="utf-8")
    print("\n" + md)
    return 0 if passed == len(results) else 1


if __name__ == "__main__":
    raise SystemExit(main())
