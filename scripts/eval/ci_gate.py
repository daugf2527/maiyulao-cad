#!/usr/bin/env python3
"""CI-ready zero-ODA verification gate (L1 hostile inputs, L2 determinism, INV metamorphic, T4/T5/T6, L3 Agent QA).

Runs deterministically in GitHub Actions without ODA or private corpora:
  - L1a: Crafted hostile inputs (libprobes.py crafted): zero crashes/timeouts, RSS <= 1024 MB, <= 10s/case
  - L1b: Geometry & clipping probes (geomprobes.py): 21/21 Even-Odd nested hole/island cases + 5/5 long-line clip
  - L2 : Public 15-DWG byte-identical determinism across RAYON_NUM_THREADS = 1, 16, 4
  - INV: Zero-ODA metamorphic invariants (translate, scale2, scale0.5, rot30, rot90) on synthetic multi-standard sheets
  - T4 : Title-block 4-field GT + unified dual-switch ablation byte-parity (`t4_titleblock_eval.py --quick`)
  - T5 : Analytic closed-form quantities (`<= 1e-6`) + cross-verb area conservation (`t5_quantities_eval.py --quick`)
  - T6 : Revision diff synthetic mutation recovery (`P >= 0.95`, `R >= 0.95`, `neg_fp == 0`) (`t6_diff_eval.py`)
  - L3 : End-to-end 60-question public engineering Agent Q&A (`accuracy >= 0.95`) (`l3_agent_qa_eval.py`)
"""
from __future__ import annotations

import json
import math
import os
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(Path(__file__).resolve().parent))
import common
import probes
from saferun import safe_run

BIN = common.cad_bin()


def check_l1_crafted() -> None:
    print("[L1a] Running crafted hostile-input probes (libprobes.py crafted)...")
    env = dict(os.environ, EVAL_SET="public", TAG="_ci")
    cp = subprocess.run(
        [sys.executable, str(ROOT / "scripts/eval/libprobes.py"), "crafted"],
        cwd=str(ROOT),
        env=env,
        capture_output=True,
        text=True,
        timeout=180,
    )
    if cp.returncode != 0:
        raise RuntimeError(f"libprobes.py crafted failed rc={cp.returncode}:\n{cp.stderr}\n{cp.stdout}")
    out_file = common.PROBES / "crafted_ci.jsonl"
    rows = [json.loads(l) for l in out_file.read_text(encoding="utf-8").splitlines() if l.strip()]
    assert len(rows) >= 15, f"Expected >= 15 crafted cases, got {len(rows)}"
    failures = []
    for r in rows:
        name = r.get("case")
        for verb, info in (r.get("res") or {}).items():
            if not isinstance(info, dict):
                continue
            if info.get("timeout") or info.get("rc") == "TIMEOUT":
                failures.append(f"{name}/{verb}: TIMEOUT ({info.get('sec')}s)")
            if (info.get("rss_mb") or 0) > 1024:
                failures.append(f"{name}/{verb}: RSS {info.get('rss_mb')} MB > 1024 MB")
            if (info.get("sec") or 0) > 10.0:
                failures.append(f"{name}/{verb}: slow {info.get('sec')}s > 10s")
            rc = info.get("rc")
            # Process must either succeed (0) or return a structured non-signal error (1-2), never SIGSEGV/SIGABRT (<0 or >=128)
            if rc is not None and (not isinstance(rc, int) or rc < 0 or rc >= 128):
                failures.append(f"{name}/{verb}: killed by signal rc={rc}")
    if failures:
        raise AssertionError("L1a crafted failures:\n  " + "\n  ".join(failures))
    print(f"  PASS L1a: {len(rows)} crafted hostile cases bounded (0 timeouts, max RSS <= 1024 MB)")


def check_l1_geom() -> None:
    print("[L1b] Running geometry & clipping probes (geomprobes.py)...")
    cp = subprocess.run(
        [sys.executable, str(ROOT / "scripts/eval/geomprobes.py")],
        cwd=str(ROOT),
        capture_output=True,
        text=True,
        timeout=180,
    )
    if cp.returncode != 0:
        raise RuntimeError(f"geomprobes.py failed rc={cp.returncode}:\n{cp.stderr}\n{cp.stdout}")
    rows = [json.loads(l) for l in cp.stdout.splitlines() if l.strip().startswith("{")]
    eo_rows = [r for r in rows if "expected_net" in r]
    clip_rows = [r for r in rows if str(r.get("case", "")).startswith("pdf_clamp_long_line")]
    assert len(eo_rows) == 21, f"Expected 21 Even-Odd cases, got {len(eo_rows)}"
    assert len(clip_rows) == 5, f"Expected 5 clip cases, got {len(clip_rows)}"
    for r in eo_rows:
        ok = r.get("ok") or {}
        if not all(ok.values()):
            raise AssertionError(f"L1b Even-Odd failure: {r}")
    for r in clip_rows:
        if r.get("pdf_rc") != 0 or r.get("jpg_rc") != 0:
            raise AssertionError(f"L1b clip rc failure: {r}")
        if abs((r.get("pdf_slope") or 0) - 0.3) > 0.01 or abs((r.get("jpg_slope") or 0) - 0.3) > 0.01:
            raise AssertionError(f"L1b clip slope failure: {r}")
    print(f"  PASS L1b: 21/21 Even-Odd nested hole/island cases + 5/5 long-line clipping cases")


def check_l2_determinism() -> None:
    print("[L2 ] Running public determinism probe (1/16/4 threads)...")
    env = dict(os.environ, EVAL_SET="public", JOBS="4")
    cp = subprocess.run(
        [sys.executable, str(ROOT / "scripts/eval/probes.py"), "determinism"],
        cwd=str(ROOT),
        env=env,
        capture_output=True,
        text=True,
        timeout=240,
    )
    if cp.returncode != 0:
        raise RuntimeError(f"probes.py determinism failed rc={cp.returncode}:\n{cp.stderr}")
    out_file = common.PROBES / "determinism_public.jsonl"
    rows = [json.loads(l) for l in out_file.read_text(encoding="utf-8").splitlines() if l.strip()]
    expected = common.dataset("public")
    if len(expected) != 15 or sorted(r.get("f", "") for r in rows) != sorted(expected):
        raise AssertionError(f"L2 incomplete or duplicate coverage: {len(rows)} rows, {len(expected)} fixtures")
    bad = [r for r in rows if any(r.get(k) != "identical" for k in ("inspect", "query_text", "measure", "audit"))]
    if bad:
        raise AssertionError(f"L2 determinism failure on {len(bad)} files: {bad[:2]}")
    print(f"  PASS L2 : {len(rows)}/{len(rows)} public DWGs byte-identical across 1/16/4 threads")


def _build_synthetic_sheet(dst: Path) -> None:
    import ezdxf

    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4
    msp = doc.modelspace()
    # Outer A1 border [0..841, 0..594]
    msp.add_lwpolyline([(0, 0), (841, 0), (841, 594), (0, 594)], close=True)
    # Two separated detail geometry clusters (sub-views) with outer + hole
    msp.add_lwpolyline([(80, 120), (300, 120), (300, 320), (80, 320)], close=True)
    msp.add_lwpolyline([(130, 170), (250, 170), (250, 270), (130, 270)], close=True)
    msp.add_lwpolyline([(420, 200), (620, 200), (620, 420), (420, 420)], close=True)
    msp.add_circle((520, 310), radius=40)
    # Linear dimensions (scale 1:1)
    d1 = msp.add_linear_dim(base=(190, 95), p1=(80, 120), p2=(300, 120), angle=0)
    d1.render()
    d2 = msp.add_linear_dim(base=(520, 175), p1=(420, 200), p2=(620, 200), angle=0)
    d2.render()
    # Title block grid in bottom-right [641..841, 0..100]
    for y in (0, 25, 50, 75, 100):
        msp.add_line((641, y), (841, y))
    for x in (641, 700, 841):
        msp.add_line((x, 0), (x, 100 if x != 700 else 50))
    for (x, y, h, s) in [
        (650, 84, 4.5, "ACME STRUCTURAL CONSULTING CO."),
        (650, 58, 8.0, "PIER 4 PILE CAP REINFORCEMENT"),
        (650, 34, 3.5, "DWG NO"),
        (710, 34, 3.5, "S1-04"),
        (650, 10, 3.5, "SCALE"),
        (710, 10, 3.5, "1:50"),
        # Design notes block (4 aligned lines)
        (40, 540, 4.5, "GENERAL NOTES:"),
        (40, 528, 4.0, "1. ALL DIMENSIONS ARE IN MILLIMETERS UNLESS NOTED."),
        (40, 516, 4.0, "2. CONCRETE GRADE SHALL BE C35 PER SPECIFICATION."),
        (40, 504, 4.0, "3. REINFORCEMENT COVER SHALL BE 50MM MINIMUM."),
    ]:
        msp.add_text(s, dxfattribs={"height": h, "insert": (x, y)})
    doc.saveas(dst)


def check_inv_metamorphic() -> None:
    print("[INV] Running zero-ODA metamorphic invariants (translate, scale2, scale0.5, rot30, rot90)...")
    with tempfile.TemporaryDirectory() as td:
        base_dxf = Path(td) / "base.dxf"
        _build_synthetic_sheet(base_dxf)
        base_f = probes.facts(str(base_dxf))
        base_a = probes.cad("audit", str(base_dxf), "--layout", "Model", "--no-rotate")
        base_cand = ((probes.cad("inspect", str(base_dxf), "--layout", "Model", "--no-rotate")["inspect"].get("title_block") or {}).get("drawing_title_candidate") or {}).get("text")
        assert base_cand == "PIER 4 PILE CAP REINFORCEMENT", f"base candidate={base_cand}"
        for kind in ("translate", "scale2", "scale0.5", "rot30", "rot90"):
            dst = Path(td) / f"{kind}.dxf"
            fails = probes.transform_dxf(str(base_dxf), kind, str(dst))
            assert not fails, f"{kind} untransformable: {fails}"
            tf = probes.facts(str(dst))
            ta = probes.cad("audit", str(dst), "--layout", "Model", "--no-rotate")
            tcand = ((probes.cad("inspect", str(dst), "--layout", "Model", "--no-rotate")["inspect"].get("title_block") or {}).get("drawing_title_candidate") or {}).get("text")
            s = 2.0 if kind == "scale2" else (0.5 if kind == "scale0.5" else 1.0)
            assert base_f["texts"] == tf["texts"], f"{kind} texts changed"
            assert base_f["tb"] == tf["tb"], f"{kind} tb changed: {base_f['tb']} vs {tf['tb']}"
            assert tcand == base_cand, f"{kind} candidate changed: {tcand}"
            assert base_f["design_notes"] == tf["design_notes"], f"{kind} design_notes changed"
            assert base_f["tables"] == tf["tables"], f"{kind} tables changed"
            assert base_f["frames"] == tf["frames"], f"{kind} frames changed"
            assert base_a["drawing_regime"] == ta["drawing_regime"], f"{kind} regime changed"
            assert abs(tf["len"] - base_f["len"] * s) / max(base_f["len"] * s, 1e-6) < 1e-3, f"{kind} len drift"
            assert abs(tf["area"] - base_f["area"] * s * s) / max(base_f["area"] * s * s, 1e-6) < 1e-3, f"{kind} area drift"
    print("  PASS INV: all 5 metamorphic transforms preserve texts, tb, title candidate, notes, tables, frames, regime, len & area")


def _run_eval_script(label: str, script_rel: str, extra_args: list[str] | None = None, timeout: int = 180) -> None:
    print(f"[{label}] Running {script_rel} {' '.join(extra_args or [])}...")
    cp = subprocess.run(
        [sys.executable, str(ROOT / script_rel), *(extra_args or [])],
        cwd=str(ROOT),
        capture_output=True,
        text=True,
        timeout=timeout,
    )
    if cp.returncode != 0:
        raise AssertionError(f"{label} ({script_rel}) failed rc={cp.returncode}:\n{cp.stderr[-1200:]}\n{cp.stdout[-1200:]}")
    tail = [ln for ln in cp.stdout.splitlines() if ln.strip()][-1:]
    print(f"  {tail[0] if tail else f'PASS {label}'}")


def check_t4_titleblock() -> None:
    _run_eval_script("T4 ", "scripts/eval/t4_titleblock_eval.py", ["--quick"])


def check_t5_quantities() -> None:
    _run_eval_script("T5 ", "scripts/eval/t5_quantities_eval.py", ["--set", "public", "--quick"])


def check_t6_diff() -> None:
    _run_eval_script("T6 ", "scripts/eval/t6_diff_eval.py")


def check_l3_agent_qa() -> None:
    _run_eval_script("L3 ", "scripts/eval/l3_agent_qa_eval.py")


def main() -> None:
    check_l1_crafted()
    check_l1_geom()
    check_l2_determinism()
    check_inv_metamorphic()
    check_t4_titleblock()
    check_t5_quantities()
    check_t6_diff()
    check_l3_agent_qa()
    print("\nALL CI GATES (L1 + L2 + INV + T4 + T5 + T6 + L3) PASSED.")


if __name__ == "__main__":
    main()
