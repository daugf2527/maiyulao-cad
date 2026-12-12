#!/usr/bin/env python3
"""True T5 Quantities Oracle Evaluator (Area + Linear Length + Cross-Verb Conservation).

Implements the T5 contract in `docs/agent_requirements.md`:
  Part A (Zero-ODA Analytic Closed-Form Gate):
    - Exact CIRCLE, ELLIPSE, bulge rounded-slot LWPOLYLINE, nested Even-Odd hole/island,
      and non-uniformly scaled INSERT Jacobian area: relative error <= 1e-6.
  Part B (Real-Drawing Independent Shapely/ezdxf Oracle when `.oracle_eval/dxf/` cache exists):
    - Compares `maiyulao-cad measure` / `measure --loops` / `audit` against independent
      `t5_oracle.py` (visible plottable planar union, excluding non-plotting layers &
      DIMENSION/ACAD_TABLE annotations) and `probes.py::oracle_length`.
    - Enforces cross-verb conservation (`measure == loops == audit` net area diff == 0).

Usage:
  .venv/bin/python scripts/eval/t5_quantities_eval.py --set public
  .venv/bin/python scripts/eval/t5_quantities_eval.py --quick   # zero-ODA analytic + public conservation
"""
from __future__ import annotations

import argparse
import json
import math
import os
import statistics
import subprocess
import sys
import tempfile
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
sys.path.insert(0, str(HERE))
import common  # noqa: E402


def _run_json(binary: str, args: list[str], timeout: int = 90) -> dict:
    cp = subprocess.run([binary, *args], capture_output=True, text=True, timeout=timeout)
    if cp.returncode != 0:
        raise RuntimeError(f"Command failed rc={cp.returncode}: {args}\n{cp.stderr[-400:]}")
    return json.loads(cp.stdout)


def _rel_err(got: float, exp: float) -> float:
    return abs(got - exp) / max(abs(exp), 1e-12)


def eval_analytic_closed_form(binary: str) -> dict:
    import ezdxf

    cases: list[dict] = []
    with tempfile.TemporaryDirectory() as td:
        td_p = Path(td)

        # 1. Exact CIRCLE (r=25) -> area = 625*pi
        p1 = td_p / "circle.dxf"
        d1 = ezdxf.new("R2010")
        d1.header["$INSUNITS"] = 4
        d1.modelspace().add_circle((100, 100), 25.0)
        d1.saveas(p1)
        cases.append(("circle_r25", p1, math.pi * 625.0, math.pi * 625.0, 2.0 * math.pi * 25.0))

        # 2. Exact ELLIPSE (a=40, b=15) -> area = 600*pi
        p2 = td_p / "ellipse.dxf"
        d2 = ezdxf.new("R2010")
        d2.header["$INSUNITS"] = 4
        d2.modelspace().add_ellipse((0, 0), major_axis=(40.0, 0.0, 0.0), ratio=15.0 / 40.0)
        d2.saveas(p2)
        cases.append(("ellipse_40x15", p2, math.pi * 600.0, math.pi * 600.0, None))

        # 3. Stadium / rounded slot (rect 40x20 + 2 semicircles r=10) -> area = 800 + 100*pi, perim = 80 + 20*pi
        p3 = td_p / "stadium_bulge.dxf"
        d3 = ezdxf.new("R2010")
        d3.header["$INSUNITS"] = 4
        d3.modelspace().add_lwpolyline(
            [(0, 0, 0, 0, 0), (40, 0, 0, 0, 1.0), (40, 20, 0, 0, 0), (0, 20, 0, 0, 1.0)],
            format="xyseb",
            close=True,
        )
        d3.saveas(p3)
        cases.append(("stadium_bulge", p3, 800.0 + math.pi * 100.0, 800.0 + math.pi * 100.0, 80.0 + 20.0 * math.pi))

        # 4. Nested Even-Odd: 100x100 outer - 40x40 hole + 10x10 island -> gross=10000, net=8500
        p4 = td_p / "nested_evenodd.dxf"
        d4 = ezdxf.new("R2010")
        d4.header["$INSUNITS"] = 4
        m4 = d4.modelspace()
        m4.add_lwpolyline([(0, 0), (100, 0), (100, 100), (0, 100)], close=True)
        m4.add_lwpolyline([(30, 30), (70, 30), (70, 70), (30, 70)], close=True)
        m4.add_lwpolyline([(45, 45), (55, 45), (55, 55), (45, 55)], close=True)
        d4.saveas(p4)
        cases.append(("nested_evenodd", p4, 10000.0, 8500.0, 400.0 + 160.0 + 40.0))

        # 5. Non-uniform INSERT Jacobian (scale x=3, y=2 on stadium 40x20 + r=10) -> area * 6
        p5 = td_p / "jacobian_insert.dxf"
        d5 = ezdxf.new("R2010")
        d5.header["$INSUNITS"] = 4
        blk = d5.blocks.new("SLOT_BLK")
        blk.add_lwpolyline(
            [(0, 0, 0, 0, 0), (40, 0, 0, 0, 1.0), (40, 20, 0, 0, 0), (0, 20, 0, 0, 1.0)],
            format="xyseb",
            close=True,
        )
        d5.modelspace().add_blockref("SLOT_BLK", (10, 20), dxfattribs={"xscale": 3.0, "yscale": 2.0})
        d5.saveas(p5)
        exp5 = 6.0 * (800.0 + math.pi * 100.0)
        cases.append(("jacobian_insert_3x2", p5, exp5, exp5, None))

        rows = []
        max_rel_err = 0.0
        conservation_mismatches = 0
        for name, fp, exp_gross, exp_net, exp_len in cases:
            m = _run_json(binary, ["measure", str(fp), "--layout", "Model", "--no-rotate", "--json"])
            lp = _run_json(binary, ["measure", str(fp), "--loops", "--layout", "Model", "--no-rotate", "--json"])
            au = _run_json(binary, ["audit", str(fp), "--layout", "Model", "--no-rotate", "--json"])

            got_g = float(m.get("total_gross_area") or 0.0)
            got_n = float(m.get("total_net_area") or 0.0)
            lp_n = float(lp.get("total_net_area") or 0.0)
            au_n = float(au.get("total_net_area_cad") if au.get("total_net_area_cad") is not None else -1.0)

            eg = _rel_err(got_g, exp_gross)
            en = _rel_err(got_n, exp_net)
            el = _rel_err(float(m.get("total_linear_length") or 0.0), exp_len) if exp_len is not None else 0.0
            max_rel_err = max(max_rel_err, eg, en, el)
            conserved = abs(got_n - lp_n) <= 1e-6 * max(abs(got_n), 1.0) and abs(got_n - au_n) <= 1e-6 * max(abs(got_n), 1.0)
            if not conserved:
                conservation_mismatches += 1
            rows.append({
                "case": name,
                "gross_rel_err": round(eg, 10),
                "net_rel_err": round(en, 10),
                "len_rel_err": round(el, 10),
                "conserved": conserved,
                "ok": eg <= 1e-6 and en <= 1e-6 and el <= 1e-6 and conserved,
            })

    return {
        "total": len(rows),
        "passed": sum(1 for r in rows if r["ok"]),
        "max_rel_err": max_rel_err,
        "conservation_mismatches": conservation_mismatches,
        "cases": rows,
    }


def eval_real_corpus(binary: str, ds_name: str, use_oracle: bool) -> dict:
    files = common.dataset(ds_name)
    has_ezdxf = False
    has_shapely = False
    if use_oracle:
        try:
            import ezdxf  # noqa: F401
            import probes  # noqa: E402
            has_ezdxf = True
        except Exception:
            has_ezdxf = False
        try:
            import shapely  # noqa: F401
            import t5_oracle  # noqa: E402
            has_shapely = has_ezdxf
        except Exception:
            has_shapely = False

    rows = []
    conservation_mismatches = 0
    gross_errs: list[float] = []
    len_errs: list[float] = []
    compared_area = 0
    within_0_5pct = 0
    within_1pct_len = 0

    for fp in files:
        try:
            m = _run_json(binary, ["measure", fp, "--layout", "Model", "--no-rotate", "--json"])
            lp = _run_json(binary, ["measure", fp, "--loops", "--layout", "Model", "--no-rotate", "--json"])
            au = _run_json(binary, ["audit", fp, "--layout", "Model", "--no-rotate", "--json"])
        except Exception as exc:
            rows.append({"id": Path(fp).name if ds_name == "public" else common.sha16(fp), "error": type(exc).__name__})
            continue

        mn = m.get("total_net_area")
        ln = lp.get("total_net_area")
        an = au.get("total_net_area_cad")
        if an is None:
            an = (au.get("loops_summary") or {}).get("total_net_area")
        comparable = all(type(n) in (float, int) and math.isfinite(n) for n in (mn, ln, an))
        conserved = comparable and all(
            abs(mn - n) <= 1e-4 * max(abs(mn), 1.0) for n in (ln, an)
        )
        if not conserved:
            conservation_mismatches += 1

        rec: dict = {
            "id": Path(fp).name if ds_name == "public" else common.sha16(fp),
            "tool_gross": m.get("total_gross_area"),
            "tool_net": mn,
            "tool_len": m.get("total_linear_length"),
            "comparable": comparable,
            "conserved": conserved,
        }

        if has_ezdxf and common.DXF_CACHE.exists():
            dxf = common.dxf_for(fp)
            if dxf.is_file():
                try:
                    if has_shapely:
                        import ezdxf
                        doc = ezdxf.readfile(str(dxf))
                        _, oa = t5_oracle.linework_faces(
                            doc,
                            check_invisible=True,
                            include_nonplot=False,
                            include_dimensions=False,
                            grid_size=1e-6,
                        )
                        tg = float(m.get("total_gross_area") or 0.0)
                        if oa > 1e-6 or tg > 1e-6:
                            re_a = _rel_err(tg, oa)
                            compared_area += 1
                            gross_errs.append(re_a)
                            if re_a <= 0.005:
                                within_0_5pct += 1
                            rec["oracle_gross"] = round(oa, 4)
                            rec["gross_rel_err"] = round(re_a, 6)
                    olen, _, _ = probes.oracle_length(str(dxf))
                    tl = float(m.get("total_linear_length") or 0.0)
                    if olen > 1e-6 or tl > 1e-6:
                        re_l = _rel_err(tl, olen)
                        len_errs.append(re_l)
                        if re_l <= 0.01:
                            within_1pct_len += 1
                        rec["oracle_len"] = round(olen, 2)
                        rec["len_rel_err"] = round(re_l, 6)
                except Exception as exc:
                    rec["oracle_err"] = type(exc).__name__
        rows.append(rec)

    summary = {
        "dataset": ds_name,
        "files": len(files),
        "errors": sum("error" in r for r in rows),
        "conservation_compared": sum(bool(r.get("comparable")) for r in rows),
        "oracle_requested": use_oracle,
        "oracle_errors": sum("oracle_err" in r for r in rows),
        "failed": [r for r in rows if not r.get("conserved") or "oracle_err" in r],
        "conservation_mismatches": conservation_mismatches,
        "oracle_length_available": has_ezdxf and common.DXF_CACHE.exists(),
        "oracle_shapely_available": has_shapely and common.DXF_CACHE.exists(),
        "area_compared": compared_area,
        "area_within_0_5pct": within_0_5pct,
        "area_median_rel_err": round(statistics.median(gross_errs), 6) if gross_errs else None,
        "len_compared": len(len_errs),
        "len_within_1pct": within_1pct_len,
        "len_median_rel_err": round(statistics.median(len_errs), 6) if len_errs else None,
    }
    return summary


def main() -> int:
    ap = argparse.ArgumentParser(description="T5 Quantities Oracle Evaluator")
    ap.add_argument("--set", default="public")
    ap.add_argument("--quick", action="store_true", help="Zero-ODA analytic + cross-verb conservation only")
    ap.add_argument("--binary", default=None)
    args = ap.parse_args()

    binary = args.binary or common.cad_bin()
    analytic = eval_analytic_closed_form(binary)
    corpus = eval_real_corpus(binary, args.set, use_oracle=not args.quick)

    out = {"analytic": analytic, "corpus": corpus}
    common.PROBES.mkdir(parents=True, exist_ok=True)
    out_file = common.PROBES / f"t5_quantities_{args.set}.json"
    out_file.write_text(json.dumps(out, ensure_ascii=False, indent=2), encoding="utf-8")
    print(json.dumps(out, ensure_ascii=False, indent=2))

    ok = (
        analytic["passed"] == analytic["total"] > 0
        and analytic["conservation_mismatches"] == 0
        and corpus["conservation_mismatches"] == 0
        and corpus["conservation_compared"] == corpus["files"] > 0
        and (args.quick or (
            corpus["area_compared"] > 0 and corpus["len_compared"] > 0
            and corpus["oracle_errors"] == 0
        ))
    )
    if not ok:
        print("T5 QUANTITIES GATE FAILED", file=sys.stderr)
        return 1
    independent = "skipped (--quick)" if args.quick else (
        f"area_within_0_5pct={corpus['area_within_0_5pct']}/{corpus['area_compared']}, "
        f"length_within_1pct={corpus['len_within_1pct']}/{corpus['len_compared']}"
    )
    print(
        f"PASS T5: analytic={analytic['passed']}/{analytic['total']} (max_rel_err={analytic['max_rel_err']:.2e}), "
        f"conserved={corpus['conservation_compared']}/{corpus['files']}, independent={independent}"
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
