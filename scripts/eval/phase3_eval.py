#!/usr/bin/env python3
"""Phase 3 semantic verification probe (MIT-safe, zero private paths).

Evaluates:
  - 3.1 extents_bbox == union(query finite physical entities), dimensional-constraint layers excluded
  - 3.3 drawing_title_candidate recall (overall + parent-directory grouped + domain ablation
        with MAIYULAO_DISABLE_TITLEBLOCK_DOMAIN=1 + external heterogeneous non-corpus title blocks)
  - 3.4 calibrated_scale accuracy, m2=null safety when uncalibrated, unit_mismatch_warning rate
  - 3.5 degraded_reasons, --budget-tokens 5000 byte budget (p90 <= 20 KB), other_layouts
"""
import collections
import concurrent.futures as cf
import json
import os
import re
import statistics
import subprocess
import sys
import tempfile
from pathlib import Path

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import common
from saferun import safe_run

B = common.cad_bin()
# Dimensional-constraint system layers, whole-name and case-insensitive like
# `cad_kernel::is_dynamic_constraint_layer` (#1329). They stay queryable but never plot,
# so `extents_bbox` leaves them out and 3.1 must too.
CONSTRAINT_LAYER = re.compile(
    r"\*(?:layernamefordynamicconstraint|adsk_constraints(?:_[0-9]+)?)", re.ASCII | re.IGNORECASE
)


def run_cad(args, env_extra=None, timeout=60):
    env = os.environ.copy()
    if env_extra:
        env.update(env_extra)
    cp = subprocess.run([B, *args], capture_output=True, text=True, env=env, timeout=timeout)
    return cp.returncode, cp.stdout, cp.stderr


def cjk_chars(s: str) -> set[str]:
    return {c for c in s if "\u4e00" <= c <= "\u9fff"}


def weak_title_hit(filename: str, candidate_text: str | None) -> bool | None:
    stem = Path(filename).stem
    # Strip leading drawing number prefixes like "12-16 ", "7.5.8-4", "附图1-1"
    stem_cjk = cjk_chars(stem)
    if len(stem_cjk) < 4:
        return None
    if not candidate_text:
        return False
    cand_cjk = cjk_chars(candidate_text)
    if not cand_cjk:
        return False
    overlap = len(stem_cjk & cand_cjk) / len(stem_cjk)
    return overlap >= 0.60


def eval_one(path: str) -> dict:
    res = {"f": path, "dir": str(Path(path).parent)}
    rc, out, err = run_cad(["inspect", path, "--layout", "Model", "--no-rotate", "--json"])
    if rc != 0:
        res["err"] = err[-160:]
        return res
    ins = json.loads(out)["inspect"]
    res["ins_bytes_default"] = len(out.encode())

    rc_b, out_b, _ = run_cad(["inspect", path, "--layout", "Model", "--no-rotate", "--budget-tokens", "5000", "--json"])
    if rc_b == 0:
        res["ins_bytes_b5000"] = len(out_b.encode())
        ins_b = json.loads(out_b)["inspect"]
        res["b5000_has_tb"] = (ins_b.get("title_block") is not None) == (ins.get("title_block") is not None)

    tb = ins.get("title_block")
    res["has_tb"] = tb is not None
    cand = (tb or {}).get("drawing_title_candidate")
    res["cand_text"] = (cand or {}).get("text")
    res["cand_score"] = (cand or {}).get("score")
    res["weak_hit"] = weak_title_hit(path, res["cand_text"])

    # Ablation run: disable domains/titleblock.rs exclusions
    rc_ab, out_ab, _ = run_cad(
        ["inspect", path, "--layout", "Model", "--no-rotate", "--fields", "title_block", "--json"],
        env_extra={"MAIYULAO_DISABLE_TITLEBLOCK_DOMAIN": "1"},
    )
    if rc_ab == 0:
        tb_ab = json.loads(out_ab)["inspect"].get("title_block")
        cand_ab = (tb_ab or {}).get("drawing_title_candidate")
        res["ablation_text"] = (cand_ab or {}).get("text")
        res["ablation_hit"] = weak_title_hit(path, res["ablation_text"])

    # 3.4 measure calibration & warning
    rc_m, out_m, _ = run_cad(["measure", path, "--layout", "Model", "--no-rotate", "--json"])
    if rc_m == 0:
        me = json.loads(out_m)
        res["unit_warn"] = me.get("unit_mismatch_warning") is not None
        res["ins_unit_warn"] = ins.get("unit_mismatch_warning") is not None
        res["scale_source"] = me.get("scale_source")
        res["m2_is_null"] = me.get("total_net_area_m2") is None
        res["cal"] = me.get("calibrated_scale")
        res["m2_reason"] = me.get("area_m2_unavailable_reason")
        res["net_area"] = me.get("total_net_area")
        res["gross_area"] = me.get("total_gross_area")

    # 3.5 layouts & degraded
    res["n_layouts"] = len(ins.get("layouts") or [])
    res["n_other_layouts"] = len(ins.get("other_layouts") or [])
    res["degraded"] = ins.get("degraded")
    res["degraded_reasons"] = ins.get("degraded_reasons") or []

    # 3.1 extents_bbox == union(query)
    eb = ins.get("extents_bbox")
    rc_q, out_q, _ = run_cad(["query", path, "--layout", "Model", "--no-rotate", "--limit", "100000", "--json"])
    if eb and rc_q == 0:
        q = json.loads(out_q)
        ents = [
            e
            for e in (q.get("entities") or [])
            if e["etype"] not in ("RAY", "XLINE", "ATTDEF", "STITCHED_TOKEN")
            and not CONSTRAINT_LAYER.fullmatch(str(e.get("layer") or ""))
        ]
        if ents:
            qbb = [
                min(e["bbox"][0] for e in ents),
                min(e["bbox"][1] for e in ents),
                max(e["bbox"][2] for e in ents),
                max(e["bbox"][3] for e in ents),
            ]
            diag = max(((eb["xmax"] - eb["xmin"]) ** 2 + (eb["ymax"] - eb["ymin"]) ** 2) ** 0.5, 1e-6)
            res["extents_vs_query_dev"] = round(
                max(abs(eb["xmin"] - qbb[0]), abs(eb["ymin"] - qbb[1]), abs(eb["xmax"] - qbb[2]), abs(eb["ymax"] - qbb[3])) / diag,
                5,
            )
    return res


def eval_external_heterogeneous_titleblocks() -> list[dict]:
    """Independent external / multi-standard (ISO, ASME, DIN, JIS, generic GB) title block gate."""
    import ezdxf

    results = []
    # 1. Real Autodesk public fixtures
    for pub in ["tests/fixtures/public_dwgs/title_block-iso.dwg", "tests/fixtures/public_dwgs/xref_office/title-block.dwg"]:
        if Path(pub).is_file():
            rc, out, _ = run_cad(["inspect", pub, "--json"])
            tb = json.loads(out)["inspect"].get("title_block") if rc == 0 else None
            results.append({
                "name": Path(pub).name,
                "drawing_title": (tb or {}).get("drawing_title"),
                "candidate": ((tb or {}).get("drawing_title_candidate") or {}).get("text"),
                "score": ((tb or {}).get("drawing_title_candidate") or {}).get("score"),
            })

    # 2. Synthetic heterogeneous templates (ISO/ASME/DIN/generic GB without explicit TITLE label)
    with tempfile.TemporaryDirectory() as td:
        def make_grid_tb(fname, col_xs, row_ys, cell_texts, h_map=None):
            doc = ezdxf.new("R2010")
            msp = doc.modelspace()
            # Outer drawing frame
            msp.add_lwpolyline([(0, 0), (841, 0), (841, 594), (0, 594)], close=True)
            # Grid lines
            for y in row_ys:
                msp.add_line((col_xs[0], y), (col_xs[-1], y))
            for x in col_xs:
                msp.add_line((x, row_ys[0]), (x, row_ys[-1]))
            for (r, c, txt) in cell_texts:
                # row 0 = top row
                x = 0.5 * (col_xs[c] + col_xs[c + 1]) - 5.0
                y_top = row_ys[len(row_ys) - 1 - r]
                y_bot = row_ys[len(row_ys) - 2 - r]
                y = 0.5 * (y_top + y_bot)
                h = (h_map or {}).get((r, c), 3.0)
                msp.add_text(txt, dxfattribs={"insert": (x, y), "height": h})
            p = os.path.join(td, fname)
            doc.saveas(p)
            rc, out, _ = run_cad(["inspect", p, "--json"])
            tb = json.loads(out)["inspect"].get("title_block") if rc == 0 else None
            rc_ab, out_ab, _ = run_cad(
                ["inspect", p, "--json"],
                env_extra={"MAIYULAO_DISABLE_TITLEBLOCK_DOMAIN": "1"},
            )
            tb_ab = json.loads(out_ab)["inspect"].get("title_block") if rc_ab == 0 else None
            return {
                "name": fname,
                "drawing_title": (tb or {}).get("drawing_title"),
                "candidate": ((tb or {}).get("drawing_title_candidate") or {}).get("text"),
                "candidate_ablation": ((tb_ab or {}).get("drawing_title_candidate") or {}).get("text"),
                "score": ((tb or {}).get("drawing_title_candidate") or {}).get("score"),
            }

        # ASME English engineering block (no explicit "TITLE" label)
        results.append(make_grid_tb(
            "asme_bridge.dxf",
            [640, 680, 720, 841],
            [0, 15, 30, 50, 65],
            [
                (0, 2, "ACME STRUCTURAL CONSULTANTS LLC"),
                (1, 0, "DRAWN BY"), (1, 1, "J. SMITH"), (1, 2, "HIGHWAY 101 RIVER CROSSING"),
                (2, 0, "CHECKED"), (2, 1, "M. CHEN"), (2, 2, "PIER 4 PILE CAP REINFORCEMENT"),
                (3, 0, "SCALE"), (3, 1, "1:50"), (3, 2, "SHEET 2 OF 8"),
            ],
            h_map={(0, 2): 4.5, (2, 2): 5.5},
        ))
        # European ISO English block (unfilled placeholder -> must return None)
        results.append(make_grid_tb(
            "iso_empty_template.dxf",
            [640, 720, 841],
            [0, 15, 30, 45, 60],
            [
                (0, 1, "FIRM NAME AND ADDRESS"),
                (1, 0, "PROJECT"), (1, 1, "PROJECT NAME AND ADDRESS"),
                (2, 0, "DRAWN"), (2, 1, "TBD"),
                (3, 0, "SCALE"), (3, 1, "SHEET 1 OF 1"),
            ],
        ))
        # Independent Chinese Architecture block (completely different layout & vocabulary)
        results.append(make_grid_tb(
            "arch_hospital_gb.dxf",
            [640, 680, 720, 841],
            [0, 14, 28, 46, 60],
            [
                (0, 2, "某省建筑设计研究院有限公司"),
                (1, 0, "设 计"), (1, 1, "王强"), (1, 2, "市第一人民医院门诊综合楼"),
                (2, 0, "校 核"), (2, 1, "李敏"), (2, 2, "地上三层病房区机电管线综合"),
                (3, 0, "比 例"), (3, 1, "1:100"), (3, 2, "共 12 张 第 3 张"),
            ],
            h_map={(0, 2): 4.5, (2, 2): 5.5},
        ))
        # Horizontal ISO/AIA block: Row 0 right column holds short English title "ROOF"
        results.append(make_grid_tb(
            "aia_horiz_roof.dxf",
            [420, 500, 600, 841],
            [0, 25, 65],
            [
                (0, 0, "DWG NO"), (0, 1, "A-201"), (0, 2, "ROOF"),
                (1, 0, "SCALE"), (1, 1, "1:100"), (1, 2, "SHEET 1 OF 6"),
            ],
            h_map={(0, 2): 7.5},
        ))
        # Horizontal ISO/AIA block: Row 0 right column holds "PUBLIC ADDRESS SYSTEM DIAGRAM"
        results.append(make_grid_tb(
            "aia_horiz_pa_diagram.dxf",
            [420, 500, 600, 841],
            [0, 25, 65],
            [
                (0, 0, "DATE"), (0, 1, "12 Sep 2022"), (0, 2, "PUBLIC ADDRESS SYSTEM DIAGRAM"),
                (1, 0, "SCALE"), (1, 1, "NTS"), (1, 2, "SHEET 3 OF 9"),
            ],
            h_map={(0, 2): 7.5},
        ))
    return results


def main():
    ds_name = os.environ.get("EVAL_SET", "dev")
    agg_only = (ds_name == "holdout") or (os.environ.get("AGGREGATE_ONLY") == "1")
    files = common.dataset(ds_name)
    jobs = int(os.environ.get("JOBS", "6"))
    with cf.ThreadPoolExecutor(jobs) as ex:
        rows = list(ex.map(eval_one, files))

    ok = [r for r in rows if "err" not in r]
    # 3.1 extents vs query
    ext_devs = [r["extents_vs_query_dev"] for r in ok if "extents_vs_query_dev" in r]
    ext_bad = [r for r in ok if r.get("extents_vs_query_dev", 0) > 0.01]
    print(f"=== 3.1 extents_bbox == union(query) ({ds_name}, n={len(ext_devs)}) ===")
    print(f"  >1% mismatches: {len(ext_bad)}/{len(ext_devs)}, max_dev={max(ext_devs) if ext_devs else None}")
    if not agg_only:
        for r in sorted(ext_bad, key=lambda x: -x["extents_vs_query_dev"])[:5]:
            print(f"    MISMATCH {Path(r['f']).name}: dev={r['extents_vs_query_dev']}")

    # 3.3 title candidate overall + per-folder + ablation
    tb_eval = [r for r in ok if r.get("has_tb") and r.get("weak_hit") is not None]
    hits = sum(1 for r in tb_eval if r["weak_hit"])
    ab_hits = sum(1 for r in tb_eval if r.get("ablation_hit"))
    rec = hits / max(len(tb_eval), 1)
    ab_rec = ab_hits / max(len(tb_eval), 1)
    print(f"\n=== 3.3 drawing_title_candidate ({ds_name}, n_tb_with_cjk_name={len(tb_eval)}) ===")
    print(f"  with domains/titleblock : {hits}/{len(tb_eval)} ({rec:.1%})")
    print(f"  ablation (no domain)    : {ab_hits}/{len(tb_eval)} ({ab_rec:.1%}), drop={(rec - ab_rec)*100:.1f}pp")

    by_dir = collections.defaultdict(list)
    for r in tb_eval:
        by_dir[r["dir"]].append(r["weak_hit"])
    folder_rates = [(sum(v) / len(v), len(v), Path(k).name) for k, v in by_dir.items() if len(v) >= 2]
    folder_rates.sort()
    if folder_rates:
        print(f"  parent-dir grouped (folders with >=2 files: {len(folder_rates)}): "
              f"median={statistics.median(x[0] for x in folder_rates):.1%}, "
              f"worst={folder_rates[0][0]:.1%} ({folder_rates[0][1]} files)")
    if not agg_only:
        misses = [r for r in tb_eval if not r["weak_hit"]]
        for r in misses[:8]:
            print(f"    MISS {Path(r['f']).name[:40]} -> cand={r['cand_text']!r} (score={r['cand_score']})")

    print("\n=== 3.3 External heterogeneous title blocks ===")
    for ex_r in eval_external_heterogeneous_titleblocks():
        print(" ", ex_r)

    # 3.4 calibrated_scale & unit warning
    u_warn = sum(1 for r in ok if r.get("unit_warn"))
    i_warn = sum(1 for r in ok if r.get("ins_unit_warn"))
    src_cnt = collections.Counter(r.get("scale_source") for r in ok)
    m2_null = sum(1 for r in ok if r.get("m2_is_null"))
    contradict = sum(
        1 for r in ok
        if not r.get("m2_is_null") and r.get("cal") and r["cal"].get("n_dims", 0) >= 2 and r["cal"].get("spread", 0) > 0.10
    )
    print(f"\n=== 3.4 calibrated_scale & m2 safety ({ds_name}, n={len(ok)}) ===")
    print(f"  measure unit_mismatch_warning : {u_warn}/{len(ok)} ({u_warn/max(len(ok),1):.1%})")
    print(f"  inspect unit_mismatch_warning : {i_warn}/{len(ok)} ({i_warn/max(len(ok),1):.1%})")
    print(f"  scale_sources                 : {dict(src_cnt)}")
    print(f"  m2=null count                 : {m2_null}/{len(ok)}, high-spread contradictions: {contradict}")

    # 3.5 inspect size & --budget-tokens 5000 & other_layouts
    sz_def = sorted(r["ins_bytes_default"] for r in ok if "ins_bytes_default" in r)
    sz_b5 = sorted(r["ins_bytes_b5000"] for r in ok if "ins_bytes_b5000" in r)
    tb_kept = sum(1 for r in ok if r.get("b5000_has_tb"))
    multi_lay = [r for r in ok if r.get("n_layouts", 0) > 1]
    multi_hint = sum(1 for r in multi_lay if r.get("n_other_layouts", 0) > 0)
    print(f"\n=== 3.5 agent actionability ({ds_name}, n={len(ok)}) ===")
    print(f"  inspect default bytes : p50={sz_def[len(sz_def)//2]//1024}KB, p90={sz_def[int(len(sz_def)*0.9)]//1024}KB, max={sz_def[-1]//1024}KB")
    print(f"  inspect --budget 5000 : p50={sz_b5[len(sz_b5)//2]//1024}KB, p90={sz_b5[int(len(sz_b5)*0.9)]//1024}KB, max={sz_b5[-1]//1024}KB (title_block preserved={tb_kept}/{len(ok)})")
    print(f"  multi-layout files with other_layouts hint: {multi_hint}/{len(multi_lay)}")


if __name__ == "__main__":
    main()
