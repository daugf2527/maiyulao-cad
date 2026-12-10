#!/usr/bin/env python3
"""L1 robustness + title-block weak-label sweep over a whole corpus (eval-only)."""
import concurrent.futures as cf, json, os, re, subprocess, sys, time, hashlib
from pathlib import Path
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from saferun import safe_run

import common
B = common.cad_bin()
OUT = common.PROBES

def one(p: Path):
    row = {"path": str(p), "size": p.stat().st_size}
    t0 = time.time()
    try:
        r = safe_run([B, "inspect", str(p), "--json"], timeout=180)
        row["rc"] = r["rc"]; row["sec"] = r["sec"]; row["rss_mb"] = r["rss_mb"]
        if r["rc"] != 0:
            row["err"] = r["err"][-300:]
            return row
        d = json.loads(r["out"])["inspect"]
        pr = d.get("probe") or {}
        tb = d.get("title_block") or {}
        row.update(
            version=pr.get("version_code"), recovered=pr.get("recovered_errors"), unknown=pr.get("unknown_entities"),
            skipped=pr.get("skipped_records"), extended=pr.get("extended_entities"), tz=pr.get("tianzheng_suspected"),
            active=d.get("active_layout"), layouts=[(l["name"], l["entities"]) for l in d.get("layouts") or []],
            vis=d.get("visible_entities"), texts=d.get("texts_total"), dims=d.get("dims_total"),
            frames=(d.get("frames") or {}).get("frame_count"), multi=d.get("multi_frame"),
            warn=d.get("warning_counts"), missing_shx=d.get("missing_shx_fonts"), needs_oda=d.get("needs_oda_fallback"),
            has_tb=bool(d.get("title_block")), tb_title=tb.get("drawing_title"), tb_no=tb.get("drawing_no"),
            tb_scale=tb.get("scale"), tb_date=tb.get("date"), tb_fields=tb.get("fields"),
            tb_grid_text=" | ".join(c for row_ in (tb.get("grid") or []) for c in row_ if c)[:600],
            bbox=d.get("bbox"), has3d=d.get("has_3d"), unit_warn=d.get("unit_mismatch_warning"),
            regime=None, ucs=d.get("ucs_deg"),
        )
    except subprocess.TimeoutExpired:
        row["rc"] = "timeout"; row["sec"] = 180
    except Exception as ex:
        row["rc"] = "driver"; row["err"] = repr(ex)[:300]
    return row

def main():
    name = sys.argv[1] if len(sys.argv) > 1 else "public"
    files, seen = [], set()
    for q in map(Path, common.dataset(name)):
        h = common.sha16(q)
        if h not in seen:
            seen.add(h); files.append(q)
    print(f"{len(files)} unique dwg", file=sys.stderr)
    out = OUT / f"sweep_inspect_{name}.jsonl"
    with open(out, "w", encoding="utf-8") as fh, cf.ThreadPoolExecutor(8) as ex:
        for i, row in enumerate(ex.map(one, files), 1):
            fh.write(json.dumps(row, ensure_ascii=False) + "\n"); fh.flush()
            if i % 50 == 0: print(f"{i}/{len(files)}", file=sys.stderr)
    print("done", out, file=sys.stderr)

if __name__ == "__main__":
    main()
