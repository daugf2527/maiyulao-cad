"""Static checks for the L4 agent-in-the-loop dev task bank.

The bank is plain data: each line is one task an agent must answer from drawings.
Answers never come from the binary under test. They come from an ezdxf expression
over a tracked DXF (recomputed here), from an ``examples/*.json`` create spec, or
from the ground truth returned by ``scripts/make_synthetic_project_set.py``.
"""

from __future__ import annotations

import json
import math
import re
from pathlib import Path

import ezdxf

ROOT = Path(__file__).resolve().parents[1]
BANK = ROOT / "tests" / "fixtures" / "eval_agent_tasks.jsonl"

KEYS = {
    "id", "split", "task", "files", "prompt", "acceptable_tools",
    "answer", "answer_source", "answer_basis", "tags",
}
EDIT_KEYS = KEYS | {"grade"}
CORE_TOOLS = {
    "cad_inspect", "cad_query", "cad_measure", "cad_render",
    "cad_audit", "cad_diff", "cad_annotate",
}
TASKS = {"T1", "T2", "T3", "T4", "T5", "T6", "T7", "T8"}
SOURCE_PREFIX = {"ezdxf": "ezdxf: ", "analytic": "analytic: ", "human": "human: "}
PROJECT_VARIANTS = {"positive", "clean"}
# Feature tags: verified drawing edits and project-level consistency.
EDIT_TAG = "F-005"
PROJECT_TAG = "F-004"

BANNED_PROMPT = [
    re.compile(r"cad_[a-z]+", re.I),
    re.compile(r"--[a-z]", re.I),
    re.compile(
        r"\b(inspect|query|measure|render|audit|diff|annotate|doctor|schema|mcp|maiyulao|cadpeek)\b",
        re.I,
    ),
    re.compile(r"handle_hex|snapshot_version|expected_old|expected_changes|json", re.I),
    re.compile(r"/home|/Users|C:\\|\.workflow", re.I),
]
GRADE_SELECT = re.compile(r"^(TEXT|ATTRIB:[A-Z0-9_]+|DIMENSION\.text)$")
OUTPUT_NAME = re.compile(r"^[A-Za-z0-9][A-Za-z0-9_.-]*\.dxf$")


def _rows() -> list[dict]:
    lines = BANK.read_text(encoding="utf-8").splitlines()
    return [json.loads(line) for line in lines]


def _is_number(value) -> bool:
    return isinstance(value, (int, float)) and not isinstance(value, bool) and math.isfinite(value)


def test_count_and_ids():
    rows = _rows()
    assert len(rows) == 30
    ids = [r["id"] for r in rows]
    assert len(set(ids)) == len(ids)
    assert all(re.fullmatch(r"L4-DEV-\d{3}", i) for i in ids), ids
    assert {r["split"] for r in rows} == {"dev"}
    assert {r["task"] for r in rows} <= TASKS


def test_record_keys():
    for r in _rows():
        expected = EDIT_KEYS if "grade" in r else KEYS
        assert set(r) == expected, r["id"]
        assert isinstance(r["prompt"], str) and r["prompt"].strip(), r["id"]
        assert isinstance(r["tags"], list) and all(isinstance(t, str) for t in r["tags"]), r["id"]


def test_files_resolve():
    for r in _rows():
        files = r["files"]
        assert isinstance(files, list) and files, r["id"]
        for ref in files:
            if ref.startswith("create:"):
                spec, _, fmt = ref.removeprefix("create:").partition("#")
                assert fmt in {"dxf", "dwg"}, (r["id"], ref)
                assert spec.startswith("examples/") and spec.endswith(".json"), (r["id"], ref)
                json.loads((ROOT / spec).read_text(encoding="utf-8"))
            elif ref.startswith("project:"):
                assert ref.removeprefix("project:") in PROJECT_VARIANTS, (r["id"], ref)
            else:
                path = ROOT / ref
                assert not Path(ref).is_absolute() and path.is_file(), (r["id"], ref)
                assert path.resolve().is_relative_to(ROOT), (r["id"], ref)


def test_tools_and_answers():
    for r in _rows():
        tools = r["acceptable_tools"]
        assert tools and set(tools) <= CORE_TOOLS, (r["id"], tools)
        answer = r["answer"]
        assert set(answer) == {"kind", "value", "tol"}, r["id"]
        kind, value, tol = answer["kind"], answer["value"], answer["tol"]
        if kind == "approx":
            assert _is_number(value), r["id"]
            assert _is_number(tol) and tol >= 0, r["id"]
        elif kind == "exact":
            assert tol is None, r["id"]
            assert isinstance(value, str) or (_is_number(value) and isinstance(value, int)), r["id"]
        elif kind == "set":
            assert tol is None, r["id"]
            assert isinstance(value, list) and all(isinstance(v, str) for v in value), r["id"]
            assert value == sorted(set(value)), r["id"]
        else:
            raise AssertionError(f"{r['id']}: unknown answer kind {kind!r}")
        source = r["answer_source"]
        assert source in SOURCE_PREFIX, (r["id"], source)
        basis = r["answer_basis"]
        assert basis.startswith(SOURCE_PREFIX[source]), (r["id"], basis)
        assert basis.removeprefix(SOURCE_PREFIX[source]).strip(), r["id"]
        if source == "ezdxf":
            assert r["files"][0].endswith(".dxf") and not r["files"][0].startswith(("create:", "project:")), r["id"]


def test_edit_grades():
    for r in _rows():
        if "grade" not in r:
            continue
        grade = r["grade"]
        assert set(grade) == {"reader", "output", "select", "replacements"}, r["id"]
        assert grade["replacements"] and len(r["files"]) == 1
        for old, new in grade["replacements"].items():
            assert old != new and old in r["prompt"] and new in r["prompt"]
            assert new in r["answer"]["value"]
        assert grade["reader"] == "ezdxf", r["id"]
        assert OUTPUT_NAME.fullmatch(grade["output"]), (r["id"], grade["output"])
        assert grade["output"] in r["prompt"], r["id"]
        assert GRADE_SELECT.fullmatch(grade["select"]), (r["id"], grade["select"])
        assert r["task"] == "T7" and r["answer"]["kind"] == "set", r["id"]
        assert r["answer_source"] == "analytic", r["id"]


def test_prompt_banned_words():
    hits = [
        (r["id"], pattern.pattern)
        for r in _rows()
        for pattern in BANNED_PROMPT
        if pattern.search(r["prompt"])
    ]
    assert not hits, hits


def test_tag_quotas():
    rows = _rows()
    edits = [r for r in rows if EDIT_TAG in r["tags"]]
    assert len(edits) >= 3
    for r in edits:
        assert r["task"] == "T7" and "grade" in r, r["id"]
    assert all(EDIT_TAG in r["tags"] for r in rows if "grade" in r)
    projects = [r for r in rows if PROJECT_TAG in r["tags"]]
    assert len(projects) >= 3
    for r in projects:
        assert r["task"] == "T8", r["id"]
        assert r["files"] and all(f.startswith("project:") for f in r["files"]), r["id"]


def test_ezdxf_answers_recompute():
    rows = [r for r in _rows() if r["answer_source"] == "ezdxf"]
    assert rows
    docs: dict[str, ezdxf.document.Drawing] = {}
    for r in rows:
        ref = r["files"][0]
        if ref not in docs:
            docs[ref] = ezdxf.readfile(ROOT / ref)
        doc = docs[ref]
        expr = r["answer_basis"].removeprefix(SOURCE_PREFIX["ezdxf"])
        got = eval(expr, {"doc": doc, "msp": doc.modelspace()})
        answer = r["answer"]
        if answer["kind"] == "approx":
            assert abs(float(got) - answer["value"]) <= answer["tol"], (r["id"], got, answer)
        elif answer["kind"] == "set":
            assert list(got) == answer["value"], (r["id"], got, answer)
        else:
            assert got == answer["value"], (r["id"], got, answer)
