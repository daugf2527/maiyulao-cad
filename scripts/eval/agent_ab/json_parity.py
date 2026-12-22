#!/usr/bin/env python3
"""Strict JSON parity between two maiyulao-cad binaries (eval-only, never shipped).

golden_parity_gate.py checks coarse invariants (entity/text/dim counts + raster SSIM >= 0.99); it
passes v11.2.1 against a v11.6.0 baseline, so it cannot prove "behaviour unchanged". This script runs
the same read-only commands with both binaries and compares canonical JSON key by key, after removing
only fields that are volatile by construction (timings, build identity). Use it as the "no regression"
gate for exp/ branches whose default build must behave exactly like the baseline.

    python3 scripts/eval/agent_ab/json_parity.py --old OLD_BIN --new NEW_BIN [--files ...] [--report r.json]

Exit 0 when every (file, command) pair is identical, 1 on any difference or one-sided failure.
"""
from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import common  # noqa: E402
from saferun import safe_run  # noqa: E402

COMMANDS = {
    "inspect": ["inspect", "{f}", "--json"],
    "query_text": ["query", "{f}", "--type", "ANY_TEXT", "--json"],
    "measure": ["measure", "{f}", "--json"],
    "measure_loops": ["measure", "{f}", "--loops", "--json"],
    "audit": ["audit", "{f}", "--json"],
}
# Volatile by construction: wall-clock timings and the identity of the binary itself.
VOLATILE_KEY = re.compile(r"(^|_)(elapsed|duration|took|timing|timings|ms|sec|seconds)$|^(build_id|version|src_hash|git_head)$")
DEFAULT_FILES = sorted(p for p in common.PUBLIC_DIR.glob("*.dwg")) + [common.REPO / "tests/fixtures/torture_master.dxf"]


def canonical(value, path=""):
    if isinstance(value, dict):
        return {k: canonical(v, f"{path}.{k}") for k, v in sorted(value.items()) if not VOLATILE_KEY.search(k)}
    if isinstance(value, list):
        return [canonical(v, f"{path}[]") for v in value]
    return value


def first_diffs(a, b, path="$", out=None, limit=8):
    out = [] if out is None else out
    if len(out) >= limit:
        return out
    if isinstance(a, dict) and isinstance(b, dict):
        for k in sorted(set(a) | set(b)):
            if k not in a or k not in b:
                out.append(f"{path}.{k}: {'missing in old' if k not in a else 'missing in new'}")
            else:
                first_diffs(a[k], b[k], f"{path}.{k}", out, limit)
            if len(out) >= limit:
                break
    elif isinstance(a, list) and isinstance(b, list):
        if len(a) != len(b):
            out.append(f"{path}: len {len(a)} -> {len(b)}")
        for i, (x, y) in enumerate(zip(a, b)):
            first_diffs(x, y, f"{path}[{i}]", out, limit)
            if len(out) >= limit:
                break
    # bool is an int subclass in Python, but JSON booleans are not numbers.
    elif isinstance(a, bool) != isinstance(b, bool) or a != b:
        out.append(f"{path}: {json.dumps(a, ensure_ascii=False)[:60]} -> {json.dumps(b, ensure_ascii=False)[:60]}")
    return out


def run(binary: str, argv: list[str], f: Path, timeout: int) -> dict:
    res = safe_run([binary, *(a.replace("{f}", str(f)) for a in argv)], timeout=timeout)
    try:
        res["json"] = canonical(json.loads(res.pop("out")))
    except (ValueError, TypeError):
        res["json"] = None
    return res


def compare_runs(old: dict, new: dict) -> tuple[str, list[str]]:
    if old["rc"] != new["rc"]:
        status = "ONE_SIDED" if 0 in (old["rc"], new["rc"]) else "DIFF"
        return status, [f"rc {old['rc']} -> {new['rc']}"]
    if old["json"] is None and new["json"] is None:
        return "SAME_FAIL", []
    if old["json"] is None or new["json"] is None:
        return "ONE_SIDED", ["JSON output missing in " + ("old" if old["json"] is None else "new")]
    diffs = first_diffs(old["json"], new["json"])
    return ("DIFF" if diffs else "SAME"), diffs


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--old", required=True, help="baseline binary (pinned, see baseline.lock.json)")
    ap.add_argument("--new", required=True, help="candidate binary")
    ap.add_argument("--files", nargs="*", type=Path, default=None, help="drawings (default: public_dwgs + torture_master)")
    ap.add_argument("--commands", default=",".join(COMMANDS), help="comma-separated subset of: " + ",".join(COMMANDS))
    ap.add_argument("--timeout", type=int, default=180)
    ap.add_argument("--report", type=Path, default=None)
    args = ap.parse_args()
    files = args.files or DEFAULT_FILES
    names = [c.strip() for c in args.commands.split(",") if c.strip()]
    rows, failed = [], 0
    for f in files:
        for name in names:
            old, new = run(args.old, COMMANDS[name], f, args.timeout), run(args.new, COMMANDS[name], f, args.timeout)
            status, diffs = compare_runs(old, new)
            failed += status in ("DIFF", "ONE_SIDED")
            rows.append({"file": f.name, "command": name, "status": status, "diffs": diffs,
                         "old_sec": old.get("sec"), "new_sec": new.get("sec"),
                         "old_rss_mb": old.get("rss_mb"), "new_rss_mb": new.get("rss_mb")})
            print(f"{status:9} {f.name:40} {name:14} {'; '.join(diffs[:2])}"[:200])
    summary = {"pairs": len(rows), "same": sum(r["status"] == "SAME" for r in rows),
               "same_fail": sum(r["status"] == "SAME_FAIL" for r in rows),
               "diff": sum(r["status"] == "DIFF" for r in rows), "one_sided": sum(r["status"] == "ONE_SIDED" for r in rows),
               "old": common.sha16(args.old), "new": common.sha16(args.new)}
    print(json.dumps(summary))
    if args.report:
        args.report.parent.mkdir(parents=True, exist_ok=True)
        args.report.write_text(json.dumps({"summary": summary, "rows": rows}, ensure_ascii=False, indent=2), encoding="utf-8")
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
