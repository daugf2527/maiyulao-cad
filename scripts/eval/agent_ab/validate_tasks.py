#!/usr/bin/env python3
"""Positive / negative controls for every task in tests/fixtures/eval_agent_ab_tasks.jsonl (eval-only).

A grader that accepts everything (or nothing) silently ruins the A/B. For each task this script:
  * builds a reference solution without any agent and asserts the runner's grade() accepts it;
  * builds a wrong solution (input left unchanged, previous version, or a wrong answer) and asserts
    grade() rejects it;
  * for answer-only audit tasks, recomputes the expected answer from the generated drawing with ezdxf.

    python3 scripts/eval/agent_ab/validate_tasks.py [--cli BIN]

Exit 0 only when every control behaves as expected.
"""
from __future__ import annotations

import argparse
import json
import math
import shutil
import subprocess
import sys
import tempfile
from collections import Counter
from pathlib import Path

import ezdxf

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent))
import agent_task_eval as ate  # noqa: E402
import common  # noqa: E402

TASKS = ate.ROOT / "tests" / "fixtures" / "eval_agent_ab_tasks.jsonl"


def _ring(n, r):
    return [[r * math.cos(2 * math.pi * k / n), r * math.sin(2 * math.pi * k / n)] for k in range(n)]


def _circle(c, r, layer):
    return {"type": "circle", "center": c, "radius": r, "layer": layer}


def _flange(outer, n, pcd_r):
    return {"units": "mm", "layers": [{"name": n_, "color": 7} for n_ in ("OUTER", "BORE", "HOLES")],
            "entities": [_circle([0, 0], outer, "OUTER"), _circle([0, 0], 40, "BORE")]
            + [_circle(c, 9, "HOLES") for c in _ring(n, pcd_r)]}


def _columns(xs, ys=(0, 7800, 15600)):
    return {"units": "mm", "layers": [{"name": "S-COLU", "color": 2}],
            "entities": [{"type": "rect", "from": [x - 200, y - 200], "to": [x + 200, y + 200], "layer": "S-COLU"}
                         for y in ys for x in xs]}


def _room(t):
    inner = [[0, 0], [3600, 0], [3600, 4200], [0, 4200]]
    outer = [[-t, -t], [3600 + t, -t], [3600 + t, 4200 + t], [-t, 4200 + t]]
    return {"units": "mm", "layers": [{"name": "A-WALL", "color": 7}],
            "entities": [{"type": "polyline", "points": p, "closed": True, "layer": "A-WALL"} for p in (inner, outer)]}


def _grid(n_dims=7):
    xs, ys = [0, 3300, 6900, 10500, 13800], [0, 6000, 8400, 14400]
    ents = [{"type": "line", "from": [x, -1000], "to": [x, 15400], "layer": "A-AXIS"} for x in xs]
    ents += [{"type": "line", "from": [-1000, y], "to": [14800, y], "layer": "A-AXIS"} for y in ys]
    dims = [{"type": "dimension", "from": [a, 0], "to": [b, 0], "axis": "x", "offset": -800, "layer": "A-DIM"}
            for a, b in zip(xs, xs[1:])]
    dims += [{"type": "dimension", "from": [0, a], "to": [0, b], "axis": "y", "offset": -800, "layer": "A-DIM"}
             for a, b in zip(ys, ys[1:])]
    return {"units": "mm", "layers": [{"name": "A-AXIS", "color": 1}, {"name": "A-DIM", "color": 3}],
            "entities": ents + dims[:n_dims]}


# task id -> (reference spec, wrong spec); output file name comes from the task's grade.output
CREATE_REFS = {
    "L4-AB-C01": (_flange(100, 8, 80), _flange(100, 6, 80)),
    "L4-AB-C02": (_columns([0, 6000, 13200, 20400, 26400]), _columns([0, 6000, 12000, 18000, 24000])),
    "L4-AB-C03": (_room(240), _room(200)),
    "L4-AB-C04": (_grid(7), _grid(6)),
    "L4-AB-Z01": (_flange(120, 12, 100), _flange(100, 8, 80)),
    "L4-AB-Z02": (_columns([0, 6000, 14400, 21600, 27600]), _columns([0, 6000, 13200, 20400, 26400])),
    "L4-AB-Z03": (_room(200), _room(240)),
}


def _create(cli: str, spec: dict, out: Path) -> None:
    cp = subprocess.run([cli, "annotate", "--create", "-", "-o", str(out), "--json"], input=json.dumps(spec),
                        capture_output=True, text=True, timeout=120)
    if cp.returncode != 0:
        raise RuntimeError(f"reference create failed: {cp.stderr[-300:]}")


def _shift_top_row(src: Path, dst: Path, dx: float) -> None:
    doc = ezdxf.readfile(src)
    inserts = list(doc.modelspace().query("INSERT"))
    top = max(e.dxf.insert.y for e in inserts)
    for e in inserts:
        if abs(e.dxf.insert.y - top) < 1e-6:
            e.translate(dx, 0, 0)
    doc.saveas(dst)


def _audit_truth(task_id: str, path: Path) -> list[str]:
    """Independent ezdxf recomputation of the answer for the generated audit drawings."""
    msp = ezdxf.readfile(path).modelspace()
    if task_id == "L4-AB-A01":
        ends = Counter()
        for e in msp.query('LINE[layer=="A-WALL"]'):
            for p in (e.dxf.start, e.dxf.end):
                ends[(round(p.x, 3), round(p.y, 3))] += 1
        dangling = [p for p, n in ends.items() if n == 1]
        names = set()
        for t in msp.query("TEXT"):
            x, y = t.dxf.insert.x, t.dxf.insert.y
            if any(abs(px - x) < 2500 and abs(py - y) < 2500 for px, py in dangling):
                names.add(t.dxf.text)
        return sorted(names)
    if task_id == "L4-AB-A02":
        key = Counter((e.dxf.layer, tuple(sorted([(round(e.dxf.start.x, 3), round(e.dxf.start.y, 3)),
                                                   (round(e.dxf.end.x, 3), round(e.dxf.end.y, 3))])))
                      for e in msp.query("LINE"))
        return sorted({layer for (layer, _), n in key.items() if n > 1})
    if task_id == "L4-AB-A03":
        out = []
        for d in msp.query("DIMENSION"):
            text = d.dxf.get("text", "")
            if text not in ("", "<>") and abs(float(text) - d.get_measurement()) > 0.5:
                out.append(text)
        return sorted(out)
    raise KeyError(task_id)


def validate(cli: str) -> list[str]:
    failures = []
    tasks = ate.load_tasks(TASKS, "dev", None)
    for task in tasks:
        tid = task["id"]
        with tempfile.TemporaryDirectory(prefix="ab-validate-") as tmp:
            ws = Path(tmp)
            files = ate.materialize(task, ws, cli)
            out = ws / task["grade"]["output"] if "grade" in task else None
            if tid in CREATE_REFS:
                good, bad = CREATE_REFS[tid]
                _create(cli, good, out)
                ok_good = ate.grade(task, None, ws)
                out.unlink()
                _create(cli, bad, out)
                ok_bad = ate.grade(task, None, ws)
            elif tid == "L4-AB-M02":
                _shift_top_row(files[0], out, 600)
                ok_good = ate.grade(task, None, ws)
                shutil.copyfile(files[0], out)  # unchanged input must fail
                ok_bad = ate.grade(task, None, ws)
            else:
                truth = _audit_truth(tid, files[0])
                if truth != task["answer"]["value"]:
                    failures.append(f"{tid}: stored answer {task['answer']['value']} != recomputed {truth}")
                ok_good = ate.grade(task, task["answer"]["value"], ws)
                ok_bad = ate.grade(task, task["answer"]["value"][:-1], ws)
            status = "ok" if ok_good and not ok_bad else "FAIL"
            if status == "FAIL":
                failures.append(f"{tid}: reference accepted={ok_good}, wrong accepted={ok_bad}")
            print(f"{status:4} {tid}  reference={'pass' if ok_good else 'reject'}  wrong={'pass' if ok_bad else 'reject'}")
    return failures


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--cli", default=None, help="maiyulao-cad binary (default: common.cad_bin())")
    args = ap.parse_args()
    failures = validate(args.cli or common.cad_bin())
    for f in failures:
        print("FAIL", f, file=sys.stderr)
    return 1 if failures else 0


if __name__ == "__main__":
    raise SystemExit(main())
