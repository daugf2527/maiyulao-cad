#!/usr/bin/env python3
"""Validate the expansion budget: bomb rejected fast on every verb; no real drawing trips it."""
import concurrent.futures as cf, json, os, re, sys, tempfile
from pathlib import Path
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from saferun import safe_run
import libprobes as L

import common
B = sys.argv[1] if len(sys.argv) > 1 else common.cad_bin()
td = tempfile.mkdtemp()
print("== bomb cases (default budget)")
for name in ["exp_fanout_4x12", "deep_nesting_200", "self_recursive_block", "mutual_recursive_block"]:
    p = os.path.join(td, f"{name}.dxf"); Path(p).write_text(L.CASES[name])
    res = {}
    for verb, args in [("inspect", ["inspect", p, "--json"]), ("query", ["query", p, "--json"]), ("measure", ["measure", p, "--json"]),
                       ("loops", ["measure", p, "--loops", "--json"]), ("render", ["render", p, "-o", os.path.join(td, "x.jpg"), "--json"]),
                       ("audit", ["audit", p, "--json"])]:
        r = safe_run([B, *args], timeout=30, mem_mb=2048)
        code = re.search(r"\[([A-Z_]+)\]", r["out"] + r["err"])
        res[verb] = (r["rc"], r["sec"], r["rss_mb"], code.group(1) if code else "")
    print(name, res)

print("== corpus estimate distribution (budget=1 forces the estimate into the error)")
files = common.dataset(os.environ.get("EVAL_SET", "public"))
env = dict(os.environ, MAIYULAO_CAD_MAX_EXPANDED="1")


def est(f):
    r = safe_run([B, "inspect", f, "--json"], timeout=120, env=env)
    m = re.search(r"produce ~(\d+) entities", r["out"] + r["err"])
    return f, int(m.group(1)) if m else None, r["rc"]


with cf.ThreadPoolExecutor(8) as ex:
    rows = list(ex.map(est, files))
vals = sorted(v for _, v, _ in rows if v is not None)
print("files", len(rows), "with estimate", len(vals), "missing", sum(1 for _, v, _ in rows if v is None))
if vals:
    print("p50", vals[len(vals) // 2], "p99", vals[int(len(vals) * 0.99)], "max", vals[-1], "over 2M:", sum(1 for v in vals if v > 2_000_000))
    top = sorted((v, os.path.basename(f)) for f, v, _ in rows if v)[-5:]
    print("top5", top)
