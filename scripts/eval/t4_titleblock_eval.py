#!/usr/bin/env python3
"""True T4 Title-Block 4-Field Ground-Truth & Unified-Ablation Evaluator.

Evaluates `inspect.title_block` against human-verified 4-field ground truth
(`drawing_title`, `drawing_no`, `scale`, `date` + `drawing_title_candidate`) in
`tests/fixtures/eval_t4_titleblock_gt.jsonl` (public MIT DWGs + multi-standard
GB/ASME/ISO/DIN/JIS/KS/AIA/ATTRIB fixtures), and optionally verifies real-corpus
dev recall + dual-switch ablation byte-parity (`MAIYULAO_DISABLE_TITLEBLOCK_DOMAIN=1`
== `MAIYULAO_DISABLE_DOMAIN_LEXICONS=1`, drop <= 10.0pp).

Targets (`docs/agent_requirements.md` §2 T4):
  - Structured fields (`drawing_title`, `drawing_no`, `scale`, `date`) Precision >= 0.95 (null allowed)
  - `drawing_title_candidate` Recall >= 0.85
  - Dual ablation switch byte-mismatch == 0
  - Real-corpus ablation drop <= 10.0pp
"""
from __future__ import annotations

import argparse
import concurrent.futures as cf
import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path

import ezdxf

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
sys.path.insert(0, str(HERE))
import common  # noqa: E402
import phase3_eval as p3  # noqa: E402

GT_PATH = ROOT / "tests/fixtures/eval_t4_titleblock_gt.jsonl"
STRUCT_FIELDS = ("drawing_title", "drawing_no", "scale", "date")


def _norm(s: str | None) -> str:
    if not s:
        return ""
    return " ".join(s.strip().split()).upper()


def _materialize_case(rec: dict, td: Path) -> Path:
    kind = rec["kind"]
    if kind == "public_file":
        return ROOT / rec["path"]
    if kind == "synthetic_grid":
        doc = ezdxf.new("R2010")
        msp = doc.modelspace()
        msp.add_lwpolyline([(0, 0), (841, 0), (841, 594), (0, 594)], close=True)
        col_xs = rec["col_xs"]
        row_ys = rec["row_ys"]
        for y in row_ys:
            msp.add_line((col_xs[0], y), (col_xs[-1], y))
        for x in col_xs:
            msp.add_line((x, row_ys[0]), (x, row_ys[-1]))
        for (r, c, txt, h) in rec["cells"]:
            x = 0.5 * (col_xs[c] + col_xs[c + 1]) - 5.0
            y_top = row_ys[len(row_ys) - 1 - r]
            y_bot = row_ys[len(row_ys) - 2 - r]
            y = 0.5 * (y_top + y_bot)
            msp.add_text(txt, dxfattribs={"insert": (x, y), "height": h})
        out = td / f"{rec['id']}.dxf"
        doc.saveas(out)
        return out
    if kind == "synthetic_attrib":
        doc = ezdxf.new("R2018", setup=True)
        msp = doc.modelspace()
        msp.add_lwpolyline([(0, 0), (841, 0), (841, 594), (0, 594)], close=True)
        blk = doc.blocks.new(f"TB_{rec['id']}")
        for (tag, prompt, _val, h, x, y) in rec["attribs"]:
            blk.add_attdef(tag, (x, y), dxfattribs={"height": h, "prompt": prompt})
        br = msp.add_blockref(f"TB_{rec['id']}", (0, 0))
        for (tag, _prompt, val, h, x, y) in rec["attribs"]:
            br.add_attrib(tag, val, (x, y), dxfattribs={"height": h})
        out = td / f"{rec['id']}.dxf"
        doc.saveas(out)
        return out
    raise ValueError(f"Unknown T4 case kind: {kind}")


def _run_inspect_tb(binary: str, path: Path, env_extra: dict[str, str] | None = None) -> tuple[dict | None, str]:
    env = os.environ.copy()
    if env_extra:
        env.update(env_extra)
    cp = subprocess.run(
        [binary, "inspect", str(path), "--json"],
        capture_output=True,
        text=True,
        env=env,
        timeout=60,
    )
    if cp.returncode != 0:
        raise RuntimeError(f"inspect failed on {path.name}: {cp.stderr[-300:]}")
    return json.loads(cp.stdout)["inspect"].get("title_block"), cp.stdout


def eval_gt_suite(binary: str) -> dict:
    records = [json.loads(l) for l in GT_PATH.read_text(encoding="utf-8").splitlines() if l.strip()]
    field_stats = {f: {"tp": 0, "fp": 0, "fn": 0, "gt_pos": 0} for f in STRUCT_FIELDS}
    cand_tp = cand_fp = cand_gt_pos = 0
    dual_switch_mismatches = 0
    details = []

    with tempfile.TemporaryDirectory() as td:
        td_p = Path(td)
        for rec in records:
            fp = _materialize_case(rec, td_p)
            tb, _ = _run_inspect_tb(binary, fp)
            tb = tb or {}
            _, raw_dom = _run_inspect_tb(binary, fp, {"MAIYULAO_DISABLE_TITLEBLOCK_DOMAIN": "1"})
            _, raw_lex = _run_inspect_tb(binary, fp, {"MAIYULAO_DISABLE_DOMAIN_LEXICONS": "1"})
            if raw_dom != raw_lex:
                dual_switch_mismatches += 1

            row = {"id": rec["id"], "fields_ok": True, "cand_ok": True}
            for f in STRUCT_FIELDS:
                exp = rec.get(f)
                got = tb.get(f)
                if exp is not None:
                    field_stats[f]["gt_pos"] += 1
                    if got is not None:
                        if _norm(got) == _norm(exp):
                            field_stats[f]["tp"] += 1
                        else:
                            field_stats[f]["fp"] += 1
                            row["fields_ok"] = False
                            row[f"{f}_err"] = {"exp": exp, "got": got}
                    else:
                        field_stats[f]["fn"] += 1
                else:
                    if got is not None:
                        field_stats[f]["fp"] += 1
                        row["fields_ok"] = False
                        row[f"{f}_fp"] = got

            exp_c = rec.get("drawing_title_candidate")
            got_c = (tb.get("drawing_title_candidate") or {}).get("text")
            if exp_c is not None:
                cand_gt_pos += 1
                if _norm(got_c) == _norm(exp_c):
                    cand_tp += 1
                else:
                    row["cand_ok"] = False
                    row["cand_err"] = {"exp": exp_c, "got": got_c}
            elif got_c is not None:
                cand_fp += 1
                row["cand_ok"] = False
                row["cand_fp"] = got_c
            details.append(row)

    per_field = {}
    tot_tp = tot_fp = tot_gt = 0
    for f, st in field_stats.items():
        p = st["tp"] / max(st["tp"] + st["fp"], 1) if (st["tp"] + st["fp"]) else 1.0
        r = st["tp"] / max(st["gt_pos"], 1) if st["gt_pos"] else 1.0
        per_field[f] = {"precision": round(p, 4), "recall": round(r, 4), **st}
        tot_tp += st["tp"]
        tot_fp += st["fp"]
        tot_gt += st["gt_pos"]

    overall_prec = tot_tp / max(tot_tp + tot_fp, 1) if (tot_tp + tot_fp) else 1.0
    cand_recall = cand_tp / max(cand_gt_pos, 1)
    return {
        "cases": len(records),
        "structured_precision": round(overall_prec, 4),
        "structured_recall": round(tot_tp / max(tot_gt, 1), 4),
        "candidate_recall": round(cand_recall, 4),
        "candidate_fp_on_blank": cand_fp,
        "dual_switch_mismatches": dual_switch_mismatches,
        "per_field": per_field,
        "failures": [d for d in details if not d["fields_ok"] or not d["cand_ok"]],
    }


def eval_dev_ablation(binary: str, ds_name: str) -> dict | None:
    try:
        files = common.dataset(ds_name)
    except Exception:
        return None
    if not files:
        return None

    def one(path: str):
        def get(env_extra=None):
            env = os.environ.copy()
            if env_extra:
                env.update(env_extra)
            cp = subprocess.run(
                [binary, "inspect", path, "--layout", "Model", "--no-rotate", "--fields", "title_block", "--json"],
                capture_output=True,
                text=True,
                env=env,
                timeout=45,
            )
            if cp.returncode != 0:
                return None, ""
            return json.loads(cp.stdout)["inspect"].get("title_block"), cp.stdout

        tb0, _ = get()
        if not tb0:
            return None
        w0 = p3.weak_title_hit(path, (tb0.get("drawing_title_candidate") or {}).get("text"))
        if w0 is None:
            return None
        tb_dom, raw_dom = get({"MAIYULAO_DISABLE_TITLEBLOCK_DOMAIN": "1"})
        tb_lex, raw_lex = get({"MAIYULAO_DISABLE_DOMAIN_LEXICONS": "1"})
        w_lex = p3.weak_title_hit(path, ((tb_lex or {}).get("drawing_title_candidate") or {}).get("text"))
        return (bool(w0), bool(w_lex), raw_dom == raw_lex)

    with cf.ThreadPoolExecutor(int(os.environ.get("JOBS", "10"))) as ex:
        rows = [r for r in ex.map(one, files) if r is not None]
    if not rows:
        return None
    n = len(rows)
    base_r = sum(r[0] for r in rows) / n
    ab_r = sum(r[1] for r in rows) / n
    return {
        "dataset": ds_name,
        "n_evaluable": n,
        "candidate_recall": round(base_r, 4),
        "ablation_recall": round(ab_r, 4),
        "ablation_drop_pp": round((base_r - ab_r) * 100.0, 2),
        "dual_switch_byte_mismatches": sum(1 for r in rows if not r[2]),
    }


def main() -> int:
    ap = argparse.ArgumentParser(description="T4 Title-Block 4-Field GT & Ablation Evaluator")
    ap.add_argument("--quick", action="store_true", help="Public + multi-standard GT suite only (CI-safe)")
    ap.add_argument("--set", default="dev", help="Optional local private split for ablation verification")
    ap.add_argument("--binary", default=None)
    args = ap.parse_args()

    binary = args.binary or common.cad_bin()
    gt = eval_gt_suite(binary)
    dev_ab = None if args.quick else eval_dev_ablation(binary, args.set)

    out = {"gt_4field": gt, "corpus_ablation": dev_ab}
    common.PROBES.mkdir(parents=True, exist_ok=True)
    (common.PROBES / "t4_titleblock_summary.json").write_text(
        json.dumps(out, ensure_ascii=False, indent=2), encoding="utf-8"
    )
    print(json.dumps(out, ensure_ascii=False, indent=2))

    ok = (
        gt["structured_precision"] >= 0.95
        and gt["candidate_recall"] >= 0.85
        and gt["dual_switch_mismatches"] == 0
    )
    if dev_ab is not None:
        ok = ok and dev_ab["ablation_drop_pp"] <= 10.0 and dev_ab["dual_switch_byte_mismatches"] == 0
    if not ok:
        print("T4 TITLEBLOCK GATE FAILED", file=sys.stderr)
        return 1
    print(
        f"PASS T4: 4-field P={gt['structured_precision']:.4f} (>=0.95), "
        f"cand R={gt['candidate_recall']:.4f} (>=0.85), dual_switch_mismatches={gt['dual_switch_mismatches']}"
        + (f", {dev_ab['dataset']} drop={dev_ab['ablation_drop_pp']}pp (<=10pp)" if dev_ab else "")
    )
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
