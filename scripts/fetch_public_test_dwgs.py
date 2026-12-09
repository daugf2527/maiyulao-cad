#!/usr/bin/env python3
# -*- coding: utf-8 -*-
"""Download curated international public standard DWG test suites for cadpeek verification.

Sources:
  - Autodesk Official AutoCAD Sample Files (10 DWGs)
  - DomCR/ACadSharp MIT Multi-Version DWG Suite (AC1014..AC1032, 7 DWGs)
  - LibreDWG Official test/test-data (4 DWGs: Dynblocks, Leader, Constraints, R13)
  - mlightcad/cad-data International Real-World DWGs (3 DWGs)
"""

from __future__ import annotations

import argparse
import sys
import urllib.request
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path

PUBLIC_DWG_MANIFEST: list[tuple[str, str, str]] = [
    # (category, filename, url)
    ("autodesk", "architectural_-_annotation_scaling_and_multileaders.dwg",
     "https://download.autodesk.com/us/samplefiles/acad/architectural_-_annotation_scaling_and_multileaders.dwg"),
    ("autodesk", "architectural_example-imperial.dwg",
     "https://download.autodesk.com/us/samplefiles/acad/architectural_example-imperial.dwg"),
    ("autodesk", "blocks_and_tables_-_metric.dwg",
     "https://download.autodesk.com/us/samplefiles/acad/blocks_and_tables_-_metric.dwg"),
    ("autodesk", "civil_example-imperial.dwg",
     "https://download.autodesk.com/us/samplefiles/acad/civil_example-imperial.dwg"),
    ("autodesk", "colorwh.dwg",
     "https://download.autodesk.com/us/samplefiles/acad/colorwh.dwg"),
    ("autodesk", "lineweights.dwg",
     "https://download.autodesk.com/us/samplefiles/acad/lineweights.dwg"),
    ("autodesk", "mechanical_example-imperial.dwg",
     "https://download.autodesk.com/us/samplefiles/acad/mechanical_example-imperial.dwg"),
    ("autodesk", "plot_screening_and_fill_patterns.dwg",
     "https://download.autodesk.com/us/samplefiles/acad/plot_screening_and_fill_patterns.dwg"),
    ("autodesk", "truetype.dwg",
     "https://download.autodesk.com/us/samplefiles/acad/truetype.dwg"),
    ("autodesk", "title_block-iso.dwg",
     "https://download.autodesk.com/us/samplefiles/acad/title_block-iso.dwg"),

    ("acadsharp", "sample_AC1014.dwg",
     "https://raw.githubusercontent.com/DomCR/ACadSharp/master/samples/sample_AC1014.dwg"),
    ("acadsharp", "sample_AC1015.dwg",
     "https://raw.githubusercontent.com/DomCR/ACadSharp/master/samples/sample_AC1015.dwg"),
    ("acadsharp", "sample_AC1018.dwg",
     "https://raw.githubusercontent.com/DomCR/ACadSharp/master/samples/sample_AC1018.dwg"),
    ("acadsharp", "sample_AC1021.dwg",
     "https://raw.githubusercontent.com/DomCR/ACadSharp/master/samples/sample_AC1021.dwg"),
    ("acadsharp", "sample_AC1024.dwg",
     "https://raw.githubusercontent.com/DomCR/ACadSharp/master/samples/sample_AC1024.dwg"),
    ("acadsharp", "sample_AC1027.dwg",
     "https://raw.githubusercontent.com/DomCR/ACadSharp/master/samples/sample_AC1027.dwg"),
    ("acadsharp", "sample_AC1032.dwg",
     "https://raw.githubusercontent.com/DomCR/ACadSharp/master/samples/sample_AC1032.dwg"),

    ("libredwg", "Dynblocks.dwg",
     "https://raw.githubusercontent.com/LibreDWG/libredwg/master/test/test-data/2018/Dynblocks.dwg"),
    ("libredwg", "Leader.dwg",
     "https://raw.githubusercontent.com/LibreDWG/libredwg/master/test/test-data/2018/Leader.dwg"),
    ("libredwg", "Constraints.dwg",
     "https://raw.githubusercontent.com/LibreDWG/libredwg/master/test/test-data/2018/Constraints.dwg"),
    ("libredwg", "example_r13.dwg",
     "https://raw.githubusercontent.com/LibreDWG/libredwg/master/test/test-data/example_r13.dwg"),

    ("mlightcad", "canteen.dwg",
     "https://raw.githubusercontent.com/mlightcad/cad-data/main/data/canteen.dwg"),
    ("mlightcad", "map-of-uae.dwg",
     "https://raw.githubusercontent.com/mlightcad/cad-data/main/data/map-of-uae.dwg"),
    ("mlightcad", "lockers.dwg",
     "https://raw.githubusercontent.com/mlightcad/cad-data/main/data/lockers.dwg"),
]


def _download_one(cat: str, fname: str, url: str, dest_root: Path, timeout: float = 45.0) -> tuple[str, bool, str]:
    out_p = dest_root / cat / fname
    out_p.parent.mkdir(parents=True, exist_ok=True)
    if out_p.is_file() and out_p.stat().st_size > 64:
        hdr = out_p.read_bytes()[:6]
        if hdr.startswith(b"AC10"):
            return f"{cat}/{fname}", True, f"cached ({out_p.stat().st_size} B, {hdr.decode('ascii', 'ignore')})"

    urls = [url]
    if "raw.githubusercontent.com" in url:
        urls.append("https://gh-proxy.com/" + url)

    last_err = ""
    for u in urls:
        try:
            req = urllib.request.Request(
                u,
                headers={"User-Agent": "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/131.0"},
            )
            with urllib.request.urlopen(req, timeout=timeout) as resp:
                data = resp.read()
            if len(data) < 64 or not data[:4] == b"AC10":
                last_err = f"invalid DWG header ({data[:12]!r})"
                continue
            tmp = out_p.with_suffix(".dwg.tmp")
            tmp.write_bytes(data)
            tmp.replace(out_p)
            return f"{cat}/{fname}", True, f"downloaded ({len(data)} B, {data[:6].decode('ascii', 'ignore')})"
        except Exception as exc:
            last_err = str(exc)
    return f"{cat}/{fname}", False, last_err


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Fetch curated public DWG test suite.")
    ap.add_argument(
        "--out-dir",
        default=str(Path(__file__).resolve().parent.parent / ".cache_public_dwgs"),
        help="Destination directory for downloaded public DWGs",
    )
    ap.add_argument("--workers", type=int, default=4, help="Parallel downloads (default: 4)")
    args = ap.parse_args(argv)

    dest = Path(args.out_dir).expanduser().resolve()
    dest.mkdir(parents=True, exist_ok=True)

    ok_cnt = 0
    with ThreadPoolExecutor(max_workers=max(1, args.workers)) as pool:
        futs = [pool.submit(_download_one, cat, fn, url, dest) for cat, fn, url in PUBLIC_DWG_MANIFEST]
        for fut in as_completed(futs):
            label, ok, msg = fut.result()
            if ok:
                ok_cnt += 1
            print(f"[{'OK' if ok else 'FAIL'}] {label}: {msg}", flush=True)

    print(f"\nSummary: {ok_cnt}/{len(PUBLIC_DWG_MANIFEST)} public DWGs ready in {dest}")
    return 0 if ok_cnt == len(PUBLIC_DWG_MANIFEST) else 1


if __name__ == "__main__":
    raise SystemExit(main())
