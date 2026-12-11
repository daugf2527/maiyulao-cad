#!/usr/bin/env python3
"""Standalone 4-Split Zero-Leakage Evaluation Reporter for `maiyulao-cad`.

Evaluates a candidate `maiyulao-cad` binary across 4 strictly separated evaluation columns
without mixing cross-split averages:
  1. `in_domain_dev`       <- <data_dir>/dev_disjoint.txt
  2. `disjoint_holdout`    <- <data_dir>/holdout_disjoint.txt
  3. `intl_public`         <- tests/fixtures/public_dwgs + .cache_public_dwgs
  4. `cross_industry_ood`  <- <data_dir>/cross_industry.txt

Reports per-split:
  - crash_rate             (process crash/timeout/invalid JSON across inspect/measure/audit)
  - titleblock_recall      (non-empty title_block or drawing_title_candidate)
  - m2_recall              (verified `total_net_area_m2` recall & unverified `header_insunits_area_m2` recall)
  - cross_verb_consistency (agreement across inspect, measure, and audit net-area / bbox invariants)
"""
from __future__ import annotations

import argparse
import concurrent.futures as cf
import hashlib
import json
import math
import os
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Any

REPO = Path(__file__).resolve().parents[2]
DEFAULT_DATA_DIR = Path(os.environ.get("CADPEEK_EVAL_DATA", Path.home() / ".config" / "cadpeek-eval"))
DEFAULT_BIN = os.environ.get(
    "CAD_BIN",
    str(REPO / "rust" / "cadpeek_rs" / "target" / "release" / "maiyulao-cad"),
)

SPLIT_ORDER = (
    "in_domain_dev",
    "disjoint_holdout",
    "intl_public",
    "cross_industry_ood",
)


def _sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as fh:
        for chunk in iter(lambda: fh.read(1 << 16), b""):
            h.update(chunk)
    return h.hexdigest()


def _load_list_file(path: Path) -> list[Path]:
    if not path.is_file():
        return []
    out: list[Path] = []
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line or line.startswith("#"):
            continue
        p = Path(line)
        if p.is_file():
            out.append(p)
    return sorted(set(out), key=lambda p: str(p))


def _discover_public_files(repo: Path) -> list[Path]:
    roots = [repo / "tests" / "fixtures" / "public_dwgs", repo / ".cache_public_dwgs"]
    found: list[Path] = []
    for root in roots:
        if not root.is_dir():
            continue
        for ext in ("*.dwg", "*.dxf", "*.DWG", "*.DXF"):
            found.extend(p for p in root.rglob(ext) if p.is_file())
    return sorted({p.resolve() for p in found}, key=lambda p: str(p))


def resolve_four_splits(repo: Path, data_dir: Path) -> dict[str, dict[str, Any]]:
    """Resolve file lists for each of the 4 strictly separated splits."""
    sources = {
        "in_domain_dev": (data_dir / "dev_disjoint.txt", _load_list_file(data_dir / "dev_disjoint.txt")),
        "disjoint_holdout": (
            data_dir / "holdout_disjoint.txt",
            _load_list_file(data_dir / "holdout_disjoint.txt"),
        ),
        "intl_public": (
            repo / "tests" / "fixtures" / "public_dwgs",
            _discover_public_files(repo),
        ),
        "cross_industry_ood": (
            data_dir / "cross_industry.txt",
            _load_list_file(data_dir / "cross_industry.txt"),
        ),
    }
    return {
        name: {"source": str(src), "files": files}
        for name, (src, files) in sources.items()
    }


def verify_zero_leakage(
    splits: dict[str, dict[str, Any]],
    check_hash: bool = False,
) -> dict[str, Any]:
    """Verify parent-directory and optional content-hash disjointness across splits."""
    parents_by_split: dict[str, set[str]] = {}
    hashes_by_split: dict[str, set[str]] = {}
    for name, info in splits.items():
        files: list[Path] = info["files"]
        parents_by_split[name] = {str(p.resolve().parent) for p in files}
        if check_hash:
            hashes_by_split[name] = {_sha256_file(p) for p in files if p.is_file()}

    parent_overlaps = []
    hash_overlaps = []
    names = list(splits.keys())
    for i in range(len(names)):
        for j in range(i + 1, len(names)):
            a, b = names[i], names[j]
            po = parents_by_split[a] & parents_by_split[b]
            if po:
                parent_overlaps.append({"pair": [a, b], "overlap_count": len(po)})
            if check_hash:
                ho = hashes_by_split[a] & hashes_by_split[b]
                if ho:
                    hash_overlaps.append({"pair": [a, b], "overlap_count": len(ho)})

    return {
        "ok": not parent_overlaps and not hash_overlaps,
        "parent_dir_overlaps": parent_overlaps,
        "content_hash_overlaps": hash_overlaps,
    }


def _run_json_verb(binary: str, args: list[str], timeout: int) -> tuple[bool, dict[str, Any] | None, str | None]:
    try:
        cp = subprocess.run(
            [binary, *args],
            capture_output=True,
            text=True,
            timeout=timeout,
        )
    except subprocess.TimeoutExpired:
        return False, None, "timeout"
    except OSError as exc:
        return False, None, f"os_error:{exc}"

    if cp.returncode < 0 or cp.returncode >= 128:
        return False, None, f"signal:{cp.returncode}"
    if cp.returncode != 0:
        return False, None, f"exit:{cp.returncode}"
    try:
        data = json.loads(cp.stdout)
    except json.JSONDecodeError as exc:
        return False, None, f"invalid_json:{exc.msg}"
    if not isinstance(data, dict):
        return False, None, "non_object_json"
    return True, data, None


def _rel_close(a: float | None, b: float | None, rel_tol: float = 1e-2, abs_tol: float = 1e-3) -> bool:
    if a is None and b is None:
        return True
    if a is None:
        return math.isfinite(b) and abs(b) <= 1e-9
    if b is None:
        return math.isfinite(a) and abs(a) <= 1e-9
    if not (math.isfinite(a) and math.isfinite(b)):
        return False
    return abs(a - b) <= max(abs_tol, rel_tol * max(abs(a), abs(b)))


def _extract_audit_net_area(audit_obj: dict[str, Any]) -> float | None:
    for key in ("total_net_area_cad", "total_net_area", "net_area"):
        v = audit_obj.get(key)
        if isinstance(v, (int, float)) and not isinstance(v, bool):
            return float(v)
    area_check = audit_obj.get("area_check") or audit_obj.get("area_summary")
    if isinstance(area_check, dict):
        for key in ("total_net_area_cad", "total_net_area", "net_area"):
            v = area_check.get(key)
            if isinstance(v, (int, float)) and not isinstance(v, bool):
                return float(v)
    return None


def _extract_bbox_tuple(raw: Any) -> tuple[float, float, float, float] | None:
    if isinstance(raw, dict):
        vals = [raw.get(k) for k in ("xmin", "ymin", "xmax", "ymax")]
        if all(isinstance(v, (int, float)) and math.isfinite(float(v)) for v in vals):
            return (float(vals[0]), float(vals[1]), float(vals[2]), float(vals[3]))
    elif isinstance(raw, (list, tuple)) and len(raw) == 4:
        if all(isinstance(v, (int, float)) and math.isfinite(float(v)) for v in raw):
            return (float(raw[0]), float(raw[1]), float(raw[2]), float(raw[3]))
    return None


def _eval_single_file(binary: str, path: Path, timeout: int) -> dict[str, Any]:
    fstr = str(path)
    ok_i, ins_root, err_i = _run_json_verb(
        binary, ["inspect", fstr, "--layout", "Model", "--no-rotate", "--json"], timeout
    )
    ok_m, meas, err_m = _run_json_verb(
        binary, ["measure", fstr, "--layout", "Model", "--no-rotate", "--json"], timeout
    )
    ok_a, aud, err_a = _run_json_verb(
        binary, ["audit", fstr, "--layout", "Model", "--no-rotate", "--json"], timeout
    )
    with tempfile.TemporaryDirectory(prefix="cad_eval_") as tmpdir:
        render_jpg = Path(tmpdir) / "render.jpg"
        ok_r, rend, err_r = _run_json_verb(
            binary,
            ["render", fstr, "-o", str(render_jpg), "--layout", "Model", "--no-rotate", "--max-px", "512", "--json"],
            timeout,
        )

    crashed = not (ok_i and ok_m and ok_a and ok_r)
    errors = {
        k: v
        for k, v in (("inspect", err_i), ("measure", err_m), ("audit", err_a), ("render", err_r))
        if v is not None
    }

    ins = (ins_root or {}).get("inspect") if isinstance(ins_root, dict) else None
    if not isinstance(ins, dict):
        ins = ins_root if isinstance(ins_root, dict) else {}
    meas = meas if isinstance(meas, dict) else {}
    aud = aud if isinstance(aud, dict) else {}
    rend = rend if isinstance(rend, dict) else {}

    # Title block recall: explicit drawing_title / drawing_no OR non-empty drawing_title_candidate
    tb = ins.get("title_block") if isinstance(ins, dict) else None
    has_tb = False
    if isinstance(tb, dict):
        cand = tb.get("drawing_title_candidate")
        has_tb = bool(
            tb.get("drawing_title")
            or tb.get("drawing_no")
            or (isinstance(cand, dict) and bool(cand.get("text")))
        )

    # Dual-tier physical area m2 recall
    verified_m2 = meas.get("total_net_area_m2")
    header_m2 = meas.get("header_insunits_area_m2")
    has_verified_m2 = isinstance(verified_m2, (int, float)) and math.isfinite(verified_m2)
    has_header_m2 = isinstance(header_m2, (int, float)) and math.isfinite(header_m2)

    # Cross-verb consistency between inspect, measure, audit, and render
    consistent = False
    if not crashed:
        m_net = meas.get("total_net_area")
        a_net = _extract_audit_net_area(aud)
        m_net_f = float(m_net) if isinstance(m_net, (int, float)) and not isinstance(m_net, bool) else None
        area_agree = _rel_close(m_net_f, a_net)

        ins_bb = _extract_bbox_tuple(ins.get("bbox") or ins.get("extents_bbox"))
        rend_bb = _extract_bbox_tuple(rend.get("bbox"))
        if ins_bb is not None and rend_bb is not None:
            bbox_agree = all(
                _rel_close(iv, rv, rel_tol=1e-2, abs_tol=1e-2)
                for iv, rv in zip(ins_bb, rend_bb)
            )
        else:
            bbox_agree = False
        consistent = area_agree and bbox_agree

    return {
        "file": path.name,
        "crashed": crashed,
        "errors": errors,
        "titleblock_hit": has_tb,
        "verified_m2_hit": has_verified_m2,
        "header_m2_hit": has_header_m2,
        "cross_verb_consistent": consistent,
    }


def evaluate_split(
    split_name: str,
    files: list[Path],
    binary: str,
    jobs: int,
    timeout: int,
    limit: int | None = None,
) -> dict[str, Any]:
    selected = files[:limit] if limit and limit > 0 else files
    if not selected:
        return {
            "split": split_name,
            "status": "empty_or_missing",
            "files_total": 0,
            "files_evaluated": 0,
            "crash_rate": None,
            "titleblock_recall": None,
            "m2_recall_verified": None,
            "m2_recall_header_fallback": None,
            "cross_verb_consistency": None,
        }

    rows: list[dict[str, Any]] = []
    with cf.ThreadPoolExecutor(max_workers=max(1, jobs)) as pool:
        futs = [pool.submit(_eval_single_file, binary, p, timeout) for p in selected]
        for fut in futs:
            rows.append(fut.result())

    n = len(rows)
    crashes = sum(1 for r in rows if r["crashed"])
    non_crash = max(1, n - crashes)
    tb_hits = sum(1 for r in rows if not r["crashed"] and r["titleblock_hit"])
    m2_v_hits = sum(1 for r in rows if not r["crashed"] and r["verified_m2_hit"])
    m2_h_hits = sum(1 for r in rows if not r["crashed"] and (r["verified_m2_hit"] or r["header_m2_hit"]))
    cons_hits = sum(1 for r in rows if r["cross_verb_consistent"])

    return {
        "split": split_name,
        "status": "evaluated",
        "files_total": len(files),
        "files_evaluated": n,
        "crashes": crashes,
        "crash_rate": round(crashes / n, 4),
        "titleblock_recall": round(tb_hits / non_crash, 4) if n > crashes else 0.0,
        "m2_recall_verified": round(m2_v_hits / non_crash, 4) if n > crashes else 0.0,
        "m2_recall_header_fallback": round(m2_h_hits / non_crash, 4) if n > crashes else 0.0,
        "cross_verb_consistency": round(cons_hits / n, 4),
        "sample_errors": [r for r in rows if r["crashed"]][:5],
    }


def format_markdown_table(report: dict[str, Any]) -> str:
    header = (
        "| Split | Files | Crash Rate | Titleblock Recall | m² Recall (Verified) | "
        "m² Recall (Header Fallback) | Cross-Verb Consistency |"
    )
    sep = "|---|---:|---:|---:|---:|---:|---:|"
    lines = [header, sep]
    for name in SPLIT_ORDER:
        col = report["splits"].get(name)
        if not col:
            continue
        def _fmt(v: float | None) -> str:
            return "N/A" if v is None else f"{v * 100:.1f}%"

        lines.append(
            f"| `{name}` | {col['files_evaluated']} | {_fmt(col['crash_rate'])} | "
            f"{_fmt(col['titleblock_recall'])} | {_fmt(col['m2_recall_verified'])} | "
            f"{_fmt(col['m2_recall_header_fallback'])} | {_fmt(col['cross_verb_consistency'])} |"
        )
    return "\n".join(lines)


def build_arg_parser() -> argparse.ArgumentParser:
    ap = argparse.ArgumentParser(
        description="Run 4-split zero-leakage evaluation report for maiyulao-cad without mixing averages."
    )
    ap.add_argument(
        "--bin",
        default=DEFAULT_BIN,
        help="Path to maiyulao-cad binary (default: CAD_BIN or release build).",
    )
    ap.add_argument(
        "--data-dir",
        type=Path,
        default=DEFAULT_DATA_DIR,
        help="Directory containing dev_disjoint.txt, holdout_disjoint.txt, cross_industry.txt.",
    )
    ap.add_argument(
        "--splits",
        nargs="+",
        choices=SPLIT_ORDER,
        default=list(SPLIT_ORDER),
        help="Subset of the 4 splits to evaluate (default: all 4).",
    )
    ap.add_argument("--jobs", type=int, default=4, help="Parallel worker threads per split.")
    ap.add_argument("--timeout", type=int, default=60, help="Per-command timeout in seconds.")
    ap.add_argument("--limit", type=int, default=None, help="Optional cap on files per split.")
    ap.add_argument(
        "--check-hash",
        action="store_true",
        help="Also verify SHA-256 content-hash disjointness across all 4 splits.",
    )
    ap.add_argument(
        "--dry-run",
        action="store_true",
        help="Only resolve splits and verify zero leakage without running the CAD binary.",
    )
    ap.add_argument(
        "--markdown",
        action="store_true",
        help="Print a 4-column Markdown summary table to stdout instead of raw JSON.",
    )
    ap.add_argument(
        "--out",
        type=Path,
        default=None,
        help="Optional path to write the full JSON report.",
    )
    return ap


def main(argv: list[str] | None = None) -> int:
    ap = build_arg_parser()
    args = ap.parse_args(argv)

    all_splits = resolve_four_splits(REPO, args.data_dir)
    leakage = verify_zero_leakage(all_splits, check_hash=args.check_hash)

    results: dict[str, Any] = {}
    if args.dry_run:
        for name in args.splits:
            files = all_splits[name]["files"]
            results[name] = {
                "split": name,
                "status": "dry_run",
                "files_total": len(files),
                "files_evaluated": 0,
                "crash_rate": None,
                "titleblock_recall": None,
                "m2_recall_verified": None,
                "m2_recall_header_fallback": None,
                "cross_verb_consistency": None,
            }
    else:
        if not Path(args.bin).is_file():
            print(f"ERROR: maiyulao-cad binary not found: {args.bin}", file=sys.stderr)
            return 2
        for name in args.splits:
            results[name] = evaluate_split(
                name,
                all_splits[name]["files"],
                binary=args.bin,
                jobs=args.jobs,
                timeout=args.timeout,
                limit=args.limit,
            )

    report = {
        "schema_version": "four_split_report.v1",
        "binary": args.bin,
        "mixed_averages_prohibited": True,
        "leakage_check": leakage,
        "splits": results,
    }

    if args.out:
        args.out.parent.mkdir(parents=True, exist_ok=True)
        args.out.write_text(json.dumps(report, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")

    if args.markdown:
        print(format_markdown_table(report))
    else:
        print(json.dumps(report, ensure_ascii=False, indent=2))

    return 0 if leakage["ok"] else 1


if __name__ == "__main__":
    sys.exit(main())
