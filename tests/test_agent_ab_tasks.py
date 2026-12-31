"""Offline checks for the agent A/B task bank (tests/fixtures/eval_agent_ab_tasks.jsonl).

No model and no CAD binary is started: the audit drawings come from the deterministic ezdxf
generators and the create/edit graders are exercised on drawings written with ezdxf directly.
scripts/eval/agent_ab/validate_tasks.py runs the full positive/negative controls with a binary.
"""

from __future__ import annotations

import math
import sys
from pathlib import Path

import ezdxf

import agent_task_eval as ate

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "scripts" / "eval" / "agent_ab"))
import dxf_checks  # noqa: E402
import gen_fixtures  # noqa: E402

AB_TASKS = ROOT / "tests" / "fixtures" / "eval_agent_ab_tasks.jsonl"


def _tasks() -> dict[str, dict]:
    return {t["id"]: t for t in ate.load_tasks(AB_TASKS, "dev", None)}


def test_bank_is_well_formed():
    tasks = _tasks()
    assert len(tasks) == 11
    for task in tasks.values():
        assert task["answer_source"] == "construction"
        assert set(task["acceptable_tools"]) <= {"cad_inspect", "cad_query", "cad_measure", "cad_render",
                                                 "cad_audit", "cad_diff", "cad_annotate"}
        for check in task.get("grade", {}).get("checks", []):
            assert check["type"] in dxf_checks.CHECKS
        for ref in task["files"]:
            if ref.startswith("create:"):
                assert (ROOT / ref.removeprefix("create:").partition("#")[0]).is_file()
            if ref.startswith("gen:"):
                assert ref.removeprefix("gen:") in gen_fixtures.GENERATORS


def test_audit_tasks_grade_against_generated_drawings(tmp_path):
    for tid in ("L4-AB-A01", "L4-AB-A02", "L4-AB-A03"):
        task = _tasks()[tid]
        files = ate.materialize(task, tmp_path / tid, "unused-cli")
        assert len(files) == 1 and files[0].is_file()
        expected = task["answer"]["value"]
        assert ate.grade(task, expected, tmp_path / tid) is True
        assert ate.grade(task, list(reversed(expected)), tmp_path / tid) is True  # order does not matter
        assert ate.grade(task, expected[:-1], tmp_path / tid) is False


def test_generators_are_deterministic(tmp_path):
    for name in gen_fixtures.GENERATORS:
        a = gen_fixtures.build(name, tmp_path / "a")
        b = gen_fixtures.build(name, tmp_path / "b")
        ents = lambda p: sorted(e.dxftype() + str(e.dxf.layer) for e in ezdxf.readfile(p).modelspace())  # noqa: E731
        assert ents(a) == ents(b)


def _flange_dxf(path: Path, holes: int, pcd_r: float, outer: float = 100) -> None:
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_circle((0, 0), outer, dxfattribs={"layer": "OUTER"})
    msp.add_circle((0, 0), 40, dxfattribs={"layer": "BORE"})
    for k in range(holes):
        a = 2 * math.pi * k / holes
        msp.add_circle((pcd_r * math.cos(a), pcd_r * math.sin(a)), 9, dxfattribs={"layer": "HOLES"})
    doc.saveas(path)


def test_create_grader_accepts_reference_and_rejects_wrong(tmp_path):
    task = _tasks()["L4-AB-C01"]
    out = tmp_path / task["grade"]["output"]
    _flange_dxf(out, 8, 80)
    assert ate.grade(task, None, tmp_path) is True
    _flange_dxf(out, 8, 81)  # holes 1 mm off the pitch circle
    assert ate.grade(task, None, tmp_path) is False
    out.unlink()
    assert ate.grade(task, None, tmp_path) is False  # missing output


def test_closed_polyline_and_insert_checks(tmp_path):
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_lwpolyline([(0, 0), (3600, 0), (3600, 4200), (0, 4200)], close=True, dxfattribs={"layer": "A-WALL"})
    path = tmp_path / "room.dxf"
    doc.saveas(path)
    ok, _ = dxf_checks.run_checks(path, [{"type": "closed_polylines", "layer": "A-WALL", "count": 1,
                                          "areas": [15120000.0], "area_tol": 1.0, "bboxes": [[0, 0, 3600, 4200]]}])
    assert ok
    ok, failures = dxf_checks.run_checks(path, [{"type": "closed_polylines", "layer": "A-WALL", "count": 2}])
    assert not ok and "count 1 != 2" in failures[0]
    ok, failures = dxf_checks.run_checks(tmp_path / "absent.dxf", [])
    assert not ok and failures[0].startswith("unreadable output")
