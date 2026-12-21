"""Offline checks for scripts/eval/agent_ab/json_parity.py (strict JSON parity between two binaries).

Only the pure comparison helpers are exercised; no binary is started.
"""

from __future__ import annotations

import importlib.util
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
_spec = importlib.util.spec_from_file_location("json_parity", ROOT / "scripts" / "eval" / "agent_ab" / "json_parity.py")
jp = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(jp)


def test_canonical_drops_only_volatile_keys():
    raw = {"ok": True, "elapsed_ms": 12, "build_id": "x", "version": "1", "timings": {"a": 1},
           "nested": {"took": 3, "total": 5, "message": "keep"}, "rows": [{"sec": 1, "id": 2}]}
    assert jp.canonical(raw) == {"nested": {"message": "keep", "total": 5}, "ok": True, "rows": [{"id": 2}]}


def test_first_diffs_reports_missing_length_and_value_changes():
    old = {"a": 1, "b": [1, 2], "c": {"x": "p"}}
    new = {"a": 2, "b": [1, 2, 3], "c": {"x": "p"}, "d": True}
    diffs = jp.first_diffs(old, new)
    assert "$.a: 1 -> 2" in diffs
    assert "$.b: len 2 -> 3" in diffs
    assert "$.d: missing in old" in diffs
    assert jp.first_diffs(old, old) == []


def test_first_diffs_respects_limit():
    old = {f"k{i}": i for i in range(20)}
    new = {f"k{i}": i + 1 for i in range(20)}
    assert len(jp.first_diffs(old, new, limit=5)) == 5
