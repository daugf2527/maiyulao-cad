#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""Run comprehensive maiyulao-cad verification across all 24 downloaded public standard DWGs."""

from __future__ import annotations

import argparse
import json
import resource
import sys
import time
from pathlib import Path
from typing import Any

from cadpeek import (
    audit_drawing,
    clear_doc_cache,
    diff_drawings,
    export_frames,
    export_pdf,
    inspect_cad,
    search_cad,
    stats_drawing,
)
from cadpeek.xrefs import probe_dwg_header


def _peak_rss_mb() -> float:
    return round(resource.getrusage(resource.RUSAGE_SELF).ru_maxrss / 1024.0, 1)


def _test_one(dwg_path: Path, root: Path, cache_dir: Path, out_dir: Path) -> dict[str, Any]:
    rel = str(dwg_path.relative_to(root))
    probe = probe_dwg_header(dwg_path)
    ver = probe.get("version_code") or "UNKNOWN"
    rec: dict[str, Any] = {
        "rel": rel,
        "category": dwg_path.parent.name,
        "file": dwg_path.name,
        "version": ver,
        "size_kb": round(dwg_path.stat().st_size / 1024.0, 1),
        "ok": True,
        "errors": [],
        "timings_s": {},
        "metrics": {},
    }

    clear_doc_cache()
    slug = rel.replace("/", "_").replace(" ", "_")

    # 1. Inspect (light color theme + preview JPG)
    t0 = time.perf_counter()
    try:
        light_jpg = out_dir / "previews_light" / f"{slug}.jpg"
        info = inspect_cad(dwg_path, preview=light_jpg, theme="color", use_cache=False, cache_dir=cache_dir)
        rec["timings_s"]["inspect_light"] = round(time.perf_counter() - t0, 3)
        geom = info.get("geometry") or {}
        rec["metrics"].update({
            "layout": info.get("active_layout"),
            "ents": geom.get("visible_entities", 0),
            "texts": info.get("text_count", 0),
            "dims": info.get("dimension_count", 0),
            "tables": len(info.get("tables") or []),
            "frames": len(info.get("frames_detected") or []),
            "light_kb": round(light_jpg.stat().st_size / 1024.0, 1) if light_jpg.is_file() else 0.0,
        })
    except Exception as exc:
        rec["ok"] = False
        rec["errors"].append(f"inspect_light: {exc}")
        return rec

    # 2. Dark theme preview render
    t0 = time.perf_counter()
    try:
        dark_jpg = out_dir / "previews_dark" / f"{slug}.jpg"
        inspect_cad(dwg_path, preview=dark_jpg, theme="dark", use_cache=True, cache_dir=cache_dir)
        rec["timings_s"]["inspect_dark"] = round(time.perf_counter() - t0, 3)
        rec["metrics"]["dark_kb"] = round(dark_jpg.stat().st_size / 1024.0, 1) if dark_jpg.is_file() else 0.0
    except Exception as exc:
        rec["ok"] = False
        rec["errors"].append(f"inspect_dark: {exc}")

    # 3. Search (SQLite warm fast path)
    t0 = time.perf_counter()
    try:
        sres = search_cad(dwg_path, r"[A-Za-z0-9\u4e00-\u9fff]{2,}", cache_dir=cache_dir)
        rec["timings_s"]["search"] = round(time.perf_counter() - t0, 3)
        rec["metrics"]["search_hits"] = len(sres.get("text_hits") or [])
    except Exception as exc:
        rec["ok"] = False
        rec["errors"].append(f"search: {exc}")

    # 4. Audit (Phase 3)
    t0 = time.perf_counter()
    try:
        ares = audit_drawing(dwg_path, cache_dir=cache_dir)
        rec["timings_s"]["audit"] = round(time.perf_counter() - t0, 3)
        rec["metrics"]["dim_anoms"] = len((ares.get("dimensions") or {}).get("suspects") or [])
        rec["metrics"]["bindings"] = len((ares.get("semantic_graph") or {}).get("leader_bindings") or [])
        rec["metrics"]["loops"] = len((ares.get("closed_loops") or {}).get("loops") or [])
    except Exception as exc:
        rec["ok"] = False
        rec["errors"].append(f"audit: {exc}")

    # 5. Stats (Phase 4)
    t0 = time.perf_counter()
    try:
        stres = stats_drawing(dwg_path, cache_dir=cache_dir)
        rec["timings_s"]["stats"] = round(time.perf_counter() - t0, 3)
        rec["metrics"]["blocks"] = (stres.get("blocks") or {}).get("unique_blocks", 0)
        rec["metrics"]["layers"] = (stres.get("layers") or {}).get("total_layers", 0)
    except Exception as exc:
        rec["ok"] = False
        rec["errors"].append(f"stats: {exc}")

    # 6. Self-diff zero-noise invariant
    t0 = time.perf_counter()
    try:
        dres = diff_drawings(dwg_path, dwg_path, cache_dir=cache_dir)
        rec["timings_s"]["diff_self"] = round(time.perf_counter() - t0, 3)
        cnt = dres.get("counts") or {}
        if cnt.get("added", 0) or cnt.get("removed", 0) or cnt.get("modified", 0):
            rec["ok"] = False
            rec["errors"].append(f"diff_self non-zero: {cnt}")
    except Exception as exc:
        rec["ok"] = False
        rec["errors"].append(f"diff_self: {exc}")

    # 7. Vector PDF export
    t0 = time.perf_counter()
    try:
        pdf_p = out_dir / "pdfs" / f"{slug}.pdf"
        export_pdf(dwg_path, out=pdf_p, theme="color", cache_dir=cache_dir)
        rec["timings_s"]["pdf"] = round(time.perf_counter() - t0, 3)
        if not (pdf_p.is_file() and pdf_p.stat().st_size > 100):
            rec["ok"] = False
            rec["errors"].append("pdf empty")
    except Exception as exc:
        rec["ok"] = False
        rec["errors"].append(f"pdf: {exc}")

    # 8. Frames detection
    try:
        fres = export_frames(dwg_path, cache_dir=cache_dir)
        rec["metrics"]["frames_auto"] = len(fres.get("frames") or [])
    except Exception as exc:
        rec["ok"] = False
        rec["errors"].append(f"frames: {exc}")

    return rec


def _render_md(report: dict[str, Any]) -> str:
    s = report["summary"]
    lines = [
        "# Maiyulao CAD (maiyulao-cad) International Public Standard DWG Test Suite",
        "",
        f"- **Suite Root**: `{report['root']}`",
        f"- **Total Public DWGs**: {s['total']} (**{s['passed']}/{s['total']} passed, {s['pass_rate_pct']}%**)",
        f"- **DWG Versions Covered**: {', '.join(f'{k} ({v})' for k, v in sorted(s['versions'].items()))}",
        f"- **Peak RSS**: `{s['peak_rss_mb']} MB`",
        "",
        "| # | Suite / File | Ver | KB | Layout | Ents | Texts | Tables | Blocks | Bindings | Light(s) | Dark(s) | Audit(s) | Diff(s) | Status |",
        "|---:|---|---|---:|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|",
    ]
    for i, r in enumerate(report["results"], start=1):
        m = r["metrics"]
        t = r["timings_s"]
        st = "PASS" if r["ok"] else f"FAIL ({'; '.join(r['errors'])[:60]})"
        lines.append(
            f"| {i} | `{r['rel']}` | {r['version']} | {r['size_kb']} | {m.get('layout', '-')} "
            f"| {m.get('ents', 0)} | {m.get('texts', 0)} | {m.get('tables', 0)} | {m.get('blocks', 0)} "
            f"| {m.get('bindings', 0)} | {t.get('inspect_light', '-')} | {t.get('inspect_dark', '-')} "
            f"| {t.get('audit', '-')} | {t.get('diff_self', '-')} | {st} |"
        )
    return "\n".join(lines) + "\n"


def main(argv: list[str] | None = None) -> int:
    base = Path(__file__).resolve().parent.parent
    ap = argparse.ArgumentParser(description="Run cadpeek against downloaded public DWG suites.")
    ap.add_argument("--root", default=str(base / ".cache_public_dwgs"))
    ap.add_argument("--cache-dir", default="/tmp/cadpeek_public_dwg_cache")
    ap.add_argument("--out-dir", default="/tmp/cadpeek_public_dwg_outputs")
    ap.add_argument("--out-md", default=str(base / "docs" / "benchmark_public_dwg_suite.md"))
    ap.add_argument("--out-json", default="/tmp/cadpeek_public_dwg_outputs/report.json")
    args = ap.parse_args(argv)

    root = Path(args.root).expanduser().resolve()
    cdir = Path(args.cache_dir).expanduser().resolve()
    odir = Path(args.out_dir).expanduser().resolve()
    cdir.mkdir(parents=True, exist_ok=True)
    odir.mkdir(parents=True, exist_ok=True)

    dwgs = sorted(p for p in root.rglob("*.dwg") if p.is_file())
    if not dwgs:
        print(f"No .dwg files found under {root}. Run scripts/fetch_public_test_dwgs.py first.", file=sys.stderr)
        return 2

    results = []
    versions: dict[str, int] = {}
    for idx, p in enumerate(dwgs, start=1):
        print(f"[{idx:02d}/{len(dwgs):02d}] {p.relative_to(root)} ...", flush=True)
        r = _test_one(p, root, cdir, odir)
        results.append(r)
        versions[r["version"]] = versions.get(r["version"], 0) + 1
        st = "PASS" if r["ok"] else f"FAIL: {r['errors']}"
        print(f"        -> {st} ({r['version']}, ents={r['metrics'].get('ents')}, light={r['timings_s'].get('inspect_light')}s)", flush=True)

    passed = sum(1 for r in results if r["ok"])
    report = {
        "root": str(root),
        "summary": {
            "total": len(results),
            "passed": passed,
            "failed": len(results) - passed,
            "pass_rate_pct": round(100.0 * passed / max(1, len(results)), 1),
            "versions": versions,
            "peak_rss_mb": _peak_rss_mb(),
        },
        "results": results,
    }
    md = _render_md(report)
    Path(args.out_md).parent.mkdir(parents=True, exist_ok=True)
    Path(args.out_md).write_text(md, encoding="utf-8")
    Path(args.out_json).parent.mkdir(parents=True, exist_ok=True)
    Path(args.out_json).write_text(json.dumps(report, ensure_ascii=False, indent=2), encoding="utf-8")
    print("\n" + md)
    return 0 if passed == len(results) else 1


if __name__ == "__main__":
    raise SystemExit(main())
