#!/usr/bin/env python3
"""Reforged 4-Dimension Automated Verification & External Referee Gate (4-State Ratchet Ledger).

Aligned strictly with project realities (`AGENTS.md` 10 capabilities, `TEST_PLAN.md`, `paired-edit-v2`):
  - Honest 4-state ledger per dimension: `strict_pass`, `diff`, `refused`, `fail` (all kept in denominator).
  - Refusals (`refused`) and field/fidelity differences (`diff`) NEVER count as `strict_pass`.
  - Anti-regression ratchet (`scripts/eval/four_dim_baseline.json` or `--baseline`):
      * Hard gate 1: `fail == 0` across every selected dimension (zero crashes, zero corrupt outputs,
        zero NTS hallucinations, zero historical regression trap failures).
      * Enforce per-bucket ceilings on comparable runs, even if new checks pass.
      * Hard gate 2: `strict_pass >= baseline_min_strict_pass` (no silent regression on real capabilities).

Zero private paths or customer identifiers exist in this script.
"""
from __future__ import annotations

import argparse
import json
import os
import platform
import re
import shutil
import subprocess
import sys
import tempfile
import time
from collections import Counter
from dataclasses import dataclass
from pathlib import Path
from typing import Any

HERE = Path(__file__).resolve().parent
REPO_ROOT = HERE.parents[1]
sys.path.insert(0, str(HERE))
sys.path.insert(0, str(REPO_ROOT / "scripts" / "ci"))

import common
from four_dim_draw_suite import run_draw_suite
from four_dim_metrics import discover_tiered_corpus, load_mupdf, stride_slice
from four_dim_perf_suite import run_perf_suite
from four_dim_render_suite import run_render_suite
from four_dim_takeoff_pdf_suite import run_pdf_dwg_suite, run_takeoff_suite

ALL_DIMS = ("draw", "render", "takeoff", "pdf-dwg", "perf")
DEFAULT_REPO_RATCHET = HERE / "four_dim_baseline.json"
_DWGREAD_ERR_RE = re.compile(r"^(?:ERROR|CRITICAL)\b")
_KNOWN_UPSTREAM_DWGREAD_RE = re.compile(
    r"Template section not found|Invalid \.files x\b|Some section size or address out of bounds",
    re.IGNORECASE,
)


@dataclass(frozen=True)
class GateConfig:
    bin_path: str
    mode: str
    pr_budget: int
    oda_bin: str | None
    bricscad_bin: str | None
    dwgread_bin: str | None
    shx_dir: str | None


def _make_cli_runner(cfg: GateConfig):
    def _runner(args: list[str], *, timeout: int = 90) -> tuple[int, dict[str, Any], str]:
        env = os.environ.copy()
        if cfg.shx_dir:
            env["MAIYULAO_SHX_DIR"] = cfg.shx_dir
        try:
            cp = subprocess.run([cfg.bin_path, *args], check=False, capture_output=True, text=True, timeout=timeout, env=env)
        except subprocess.TimeoutExpired:
            return 124, {}, f"timeout({timeout}s)"
        payload: dict[str, Any] = {}
        out = cp.stdout.strip()
        if out:
            try:
                payload = json.loads(out)
            except json.JSONDecodeError:
                idx = out.rfind("}")
                if idx != -1:
                    try:
                        payload = json.loads(out[: idx + 1])
                    except json.JSONDecodeError:
                        payload = {}
        return cp.returncode, payload, (cp.stderr or out)[:350]

    return _runner


def _make_dwgread_fn(dwgread_bin: str | None):
    def _check(dwg_path: Path) -> int | None:
        if not dwgread_bin or dwg_path.suffix.lower() != ".dwg":
            return None
        cp = subprocess.run(
            [dwgread_bin, "-v1", str(dwg_path)],
            check=False,
            capture_output=True,
            text=True,
            errors="replace",
            timeout=45,
        )
        combined = (cp.stdout or "") + "\n" + (cp.stderr or "")
        core_errs = sum(
            1
            for ln in combined.splitlines()
            if _DWGREAD_ERR_RE.match(ln.strip()) and not _KNOWN_UPSTREAM_DWGREAD_RE.search(ln)
        )
        return core_errs + (0 if cp.returncode == 0 else 1)

    return _check


def _make_bricscad_runner(bricscad_bin: str | None):
    if not bricscad_bin:
        return None

    def _run_bc(scr_lines: list[str], work: Path, timeout: int = 50) -> tuple[int, str]:
        scr = work / "bc_job.scr"
        scr.write_text("\n".join(scr_lines) + "\n", encoding="utf-8")
        env = os.environ.copy()
        env.pop("WAYLAND_DISPLAY", None)
        env.pop("XAUTHORITY", None)
        env["GTK_IM_MODULE"] = "none"
        env["QT_IM_MODULE"] = "none"
        env["XMODIFIERS"] = "@im=none"
        cp = subprocess.run(
            [
                "xvfb-run",
                "-a",
                "-s",
                "-screen 0 1280x800x24 -nolisten tcp",
                "timeout",
                str(timeout),
                bricscad_bin,
                "-l",
                "-b",
                str(scr),
            ],
            check=False,
            capture_output=True,
            text=True,
            errors="replace",
            env=env,
        )
        return cp.returncode, (cp.stdout or "") + "\n" + (cp.stderr or "")

    return _run_bc


def observed_limits(dimensions: dict[str, Any]) -> tuple[dict[str, int], dict[str, dict[str, int]]]:
    return (
        {d: row["tally"]["strict_pass"] for d, row in dimensions.items()},
        {d: {k: row["tally"][k] for k in ("diff", "refused")} for d, row in dimensions.items()},
    )


def read_limits(path: Path) -> tuple[dict[str, int], dict[str, dict[str, int]]]:
    data = json.loads(path.read_text(encoding="utf-8"))
    if not isinstance(data, dict):
        raise ValueError("expected JSON object")
    if "dimensions" in data:
        floors, limits = observed_limits(data["dimensions"])
    else:
        floors = data["ratchet_floors"]
        limits = data.get("ratchet_ceilings", {})
    if not floors or not isinstance(floors, dict) or not isinstance(limits, dict):
        raise ValueError("missing or invalid dimension limits")
    if (limits or data.get("schema") == 2) and floors.keys() != limits.keys():
        raise ValueError("ceilings must cover exactly the baseline dimensions")
    for d, floor in floors.items():
        if d not in ALL_DIMS or type(floor) is not int or floor < 0:
            raise ValueError(f"invalid floor for {d}")
        if d in limits:
            row = limits[d]
            if not isinstance(row, dict) or set(row) != {"diff", "refused"} or any(
                type(n) is not int or n < 0 for n in row.values()
            ):
                raise ValueError(f"invalid bucket limits for {d}")
    return floors, limits


def evaluate_ratchet(
    dimensions: dict[str, dict[str, Any]],
    ratchet_floors: dict[str, int],
    ceilings: dict[str, dict[str, int]] | None = None,
) -> tuple[bool, dict[str, dict[str, Any]]]:
    verdicts: dict[str, dict[str, Any]] = {}
    all_ok = True
    for dim, res in dimensions.items():
        t = res["tally"]
        floor = int(ratchet_floors.get(dim, 0))
        limits = (ceilings or {}).get(dim, {})
        excess = {k: t[k] - limit for k, limit in limits.items() if t[k] > limit}
        dim_ok = (t["fail"] == 0) and (t["strict_pass"] >= floor) and not excess
        all_ok = all_ok and dim_ok
        verdicts[dim] = {
            "ok": dim_ok,
            "strict_pass": t["strict_pass"],
            "floor": floor,
            "ceilings": limits,
            "excess": excess,
            "diff": t["diff"],
            "refused": t["refused"],
            "fail": t["fail"],
            "total": t["total"],
        }
    return all_ok, verdicts


def _print_ledger_table(report: dict[str, Any]) -> None:
    print("\n=== 四大维度真实记分账本与防退化棘轮总表 (4-State Honest Referee Ledger) ===")
    print(
        f"模式: {report['mode']} | 抽样真图: {report['corpus_selected']} 张 | "
        f"外部裁判: {', '.join(report['active_referees'])} | 耗时: {report['elapsed_s']}s"
    )
    print("-" * 100)
    print(f"{'状态':6s} {'维度与核心防坑范围':40s} | {'严格相符':>8s} | {'有差异':>6s} | {'保护拒绝':>8s} | {'硬失败':>6s} | {'棘轮底线':>8s}")
    print("-" * 100)
    titles = {
        "draw": "1. 画图编辑 (动态块/版本/反编译6坑/关联/商业双向)",
        "render": "2. 渲染出图 (SHX缺字/隐藏层/遮罩/三阅读器/布局对照)",
        "takeoff": "3. 工程算量 (手算7项/三面积区分/36房/6脏图/预算拒绝)",
        "pdf-dwg": "4. PDF↔DWG (选页/块与尺寸保留/带比例回量/模板段)",
        "perf": "5. 耗时内存 (户型与食堂大图预热+中位耗时与峰值RSS)",
    }
    for dim, v in report["ratchet_verdicts"].items():
        tag = "PASS" if v["ok"] else "FAIL"
        sp_str = f"{v['strict_pass']}/{v['total']}"
        fl_str = f">={v['floor']}"
        print(
            f"[{tag}] {titles.get(dim, dim):40s} | {sp_str:>8s} | {v['diff']:>6d} | "
            f"{v['refused']:>8d} | {v['fail']:>6d} | {fl_str:>8s}"
        )
        if v["excess"]:
            print(f"  * [{dim}] exceeded baseline by {v['excess']}")
    print("-" * 100)
    for dim, res in report["dimensions"].items():
        samples = res["tally"].get("non_pass_samples") or []
        if samples:
            brief = ", ".join(f"{s['id']}({s['status']})" for s in samples[:4])
            more = f" ...+{len(samples) - 4}" if len(samples) > 4 else ""
            print(f"  * [{dim}] 非满分明细(保留分母): {brief}{more}")
    structure = (report["dimensions"].get("pdf-dwg") or {}).get("structure_recovery") or {}
    for line in structure_summary_lines(structure.get("summary") or {}):
        print(line)


def structure_summary_lines(summary: dict[str, dict[str, Any]]) -> list[str]:
    """One ledger line per structure-recovery variant (#920).

    A variant is silent only when nothing ran for it at all: a row that failed before its
    variants ran (`row_errors`) is printed even with no samples, so a matrix that failed outright
    stays visible next to the ledger.
    """
    lines: list[str] = []
    for variant, row in summary.items():
        row_errors = int(row.get("row_errors") or 0)
        if not row.get("samples") and not row_errors:
            continue
        lost = ", ".join(f"{m}={n}" for m, n in (row.get("mismatch") or {}).items() if n) or "-"
        lines.append(
            f"  * [pdf-dwg 结构恢复/{variant}] 结构等价 {row.get('equivalent', 0)}/{row.get('samples', 0)} | "
            f"源身份可用 {row.get('identity_available', 0)} | 出错 {row.get('errors', 0)} "
            f"(整行失败 {row_errors}) | 不一致: {lost}"
        )
    return lines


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
    commit = os.environ.get("GITHUB_SHA") or _git_head(REPO_ROOT)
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


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--bin", default=None, help="Path to maiyulao-cad binary")
    ap.add_argument("--mode", choices=("pr", "full"), default="pr")
    ap.add_argument("--dims", default="all", help="Comma-separated subset of draw,render,takeoff,pdf-dwg or 'all'")
    ap.add_argument("--corpus-dir", action="append", default=[], help="Corpus root(s) to scan (repeatable)")
    ap.add_argument("--pr-budget", type=int, default=30, help="Tiered CAD sample budget in --mode pr")
    ap.add_argument("--jobs", type=int, default=4, help="Worker concurrency hint")
    ap.add_argument("--oda-bin", default=os.environ.get("ODA_BIN"), help="Optional ODAFileConverter binary")
    ap.add_argument("--bricscad-bin", default=None, help="Optional BricsCAD binary for headless Xvfb checks")
    ap.add_argument("--shx-dir", default=os.environ.get("MAIYULAO_SHX_DIR"), help="Optional SHX font directory")
    ap.add_argument("--out", default=None, help="Optional JSON report path")
    ap.add_argument("--baseline", default=None, help="Optional ratchet baseline JSON path")
    ap.add_argument("--update-ratchet", default=None, help="Write observed strict_pass counts as ratchet JSON")
    ap.add_argument("--profile", default=None, help="Build profile tag for run envelope (e.g. ci, release)")
    ap.add_argument("--runner-class", default=None, help="Runner class tag for run envelope (e.g. github-hosted, 8c16g)")
    ap.add_argument("--corpus-sha", default=None, help="Corpus commit SHA or manifest hash for run envelope")
    return ap.parse_args(argv)


def main(argv: list[str] | None = None) -> int:
    t0 = time.monotonic()
    ns = parse_args(argv)
    bin_path = str(Path(ns.bin).resolve()) if ns.bin else common.cad_bin()
    if not Path(bin_path).is_file():
        print(f"ERROR: maiyulao-cad binary not found: {bin_path}", file=sys.stderr)
        return 2

    dims = list(ALL_DIMS) if ns.dims == "all" else [d.strip() for d in ns.dims.split(",") if d.strip()]
    if any(d not in ALL_DIMS for d in dims):
        print(f"ERROR: unknown dimension in {dims}; valid: {ALL_DIMS}", file=sys.stderr)
        return 2

    roots = [Path(p).resolve() for p in ns.corpus_dir if Path(p).is_dir()]
    if not roots:
        roots = [REPO_ROOT / "tests" / "fixtures" / "public_dwgs"]
    items = discover_tiered_corpus(roots, mode=ns.mode, pr_budget=ns.pr_budget)
    cad_items = [it for it in items if it.ext in {".dwg", ".dxf"}]
    pdf_items = [it for it in items if it.ext == ".pdf"]

    cfg = GateConfig(
        bin_path=bin_path,
        mode=ns.mode,
        pr_budget=ns.pr_budget,
        oda_bin=ns.oda_bin if (ns.oda_bin and Path(ns.oda_bin).is_file()) else None,
        bricscad_bin=ns.bricscad_bin if (ns.bricscad_bin and Path(ns.bricscad_bin).is_file()) else None,
        dwgread_bin=shutil.which("dwgread"),
        shx_dir=ns.shx_dir,
    )
    runner = _make_cli_runner(cfg)
    dwgread_fn = _make_dwgread_fn(cfg.dwgread_bin)
    bc_runner = _make_bricscad_runner(cfg.bricscad_bin)

    referees = ["ezdxf"]
    for label, cmd in (("Poppler", "pdftoppm"), ("Ghostscript", "gs"), ("LibreDWG", "dwgread")):
        if shutil.which(cmd):
            referees.append(label)
    try:
        load_mupdf()
        referees.append("MuPDF")
    except ImportError:
        pass
    if cfg.oda_bin:
        referees.append("ODA")
    if cfg.bricscad_bin:
        referees.append("BricsCAD-Xvfb")

    results: dict[str, dict[str, Any]] = {}
    with tempfile.TemporaryDirectory(prefix="cad_reforged_4dim_") as tmp_str:
        work = Path(tmp_str)
        if "draw" in dims:
            draw_sample = cad_items if cfg.mode == "full" else stride_slice(cad_items, 14)
            results["draw"] = run_draw_suite(
                bin_path=cfg.bin_path,
                mode=cfg.mode,
                runner=runner,
                bricscad_runner=bc_runner,
                oda_bin=cfg.oda_bin,
                dwgread_fn=dwgread_fn,
                repo_root=REPO_ROOT,
                corpus_sample=draw_sample,
                work_dir=work / "draw",
            )
        if "render" in dims:
            render_sample = cad_items if cfg.mode == "full" else stride_slice(cad_items, 12)
            results["render"] = run_render_suite(
                runner=runner,
                bricscad_runner=bc_runner,
                corpus_sample=render_sample,
                work_dir=work / "render",
            )
        if "takeoff" in dims:
            takeoff_sample = cad_items if cfg.mode == "full" else stride_slice(cad_items, 14)
            results["takeoff"] = run_takeoff_suite(
                bin_path=cfg.bin_path,
                runner=runner,
                repo_root=REPO_ROOT,
                oda_bin=cfg.oda_bin,
                corpus_sample=takeoff_sample,
                work_dir=work / "takeoff",
            )
        if "pdf-dwg" in dims:
            pdf_sample = (pdf_items + cad_items) if cfg.mode == "full" else (pdf_items[:10] + stride_slice(cad_items, 8))
            results["pdf-dwg"] = run_pdf_dwg_suite(
                bin_path=cfg.bin_path,
                runner=runner,
                bricscad_runner=bc_runner,
                repo_root=REPO_ROOT,
                dwgread_fn=dwgread_fn,
                corpus_sample=pdf_sample,
                work_dir=work / "pdf_dwg",
            )
        if "perf" in dims:
            results["perf"] = run_perf_suite(
                bin_path=cfg.bin_path,
                repo_root=REPO_ROOT,
                mode=cfg.mode,
                shx_dir=cfg.shx_dir,
                work_dir=work / "perf",
            )

    baseline = Path(ns.baseline) if ns.baseline else (
        DEFAULT_REPO_RATCHET if cfg.mode == "pr" and not cfg.bricscad_bin else None
    )
    try:
        floors, ceilings = read_limits(baseline) if baseline else ({}, {})
    except (OSError, KeyError, TypeError, ValueError) as exc:
        print(f"ERROR: invalid baseline {baseline}: {exc}", file=sys.stderr)
        return 2
    overall_ok, verdicts = evaluate_ratchet(results, floors, ceilings)
    if ns.update_ratchet and overall_ok:
        new_floors, new_limits = observed_limits(results)
        snapshot = {"schema": 2, "mode": cfg.mode, "ratchet_floors": new_floors,
                    "ratchet_ceilings": new_limits}
        Path(ns.update_ratchet).write_text(json.dumps(snapshot, indent=2) + "\n", encoding="utf-8")

    elapsed_s = round(time.monotonic() - t0, 2)
    env_meta = build_run_envelope(
        bin_path=bin_path,
        roots=roots,
        jobs=ns.jobs,
        elapsed_s=elapsed_s,
        dimensions=results,
        profile=ns.profile,
        runner_class=ns.runner_class,
        corpus_sha=ns.corpus_sha,
    )
    report = {
        "ok": overall_ok,
        "mode": cfg.mode,
        "elapsed_s": elapsed_s,
        "env": env_meta,
        "corpus_selected": len(items),
        "tier_breakdown": dict(Counter(it.tier for it in items)),
        "active_referees": referees,
        "ratchet_verdicts": verdicts,
        "dimensions": results,
    }
    if ns.out:
        out_p = Path(ns.out)
        out_p.parent.mkdir(parents=True, exist_ok=True)
        out_p.write_text(json.dumps(report, indent=2, ensure_ascii=False), encoding="utf-8")

    _print_ledger_table(report)
    return 0 if overall_ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
