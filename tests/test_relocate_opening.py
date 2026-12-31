"""Whole-opening example: retain native identities and reject ambiguous plans."""

import json
import os
import subprocess
from hashlib import sha256
from pathlib import Path

import pytest

EXAMPLES = Path(__file__).resolve().parents[1] / "examples"


def run(directory, *args, success=True):
    proc = subprocess.run(
        [os.environ["CAD_BIN"], *args, "--json"],
        cwd=directory,
        capture_output=True,
        text=True,
        timeout=60,
        check=False,
    )
    data = json.loads(proc.stdout)
    assert (proc.returncode == 0) == success and data["ok"] == success, data
    return data


def prepare(tmp_path, spec):
    (tmp_path / "input.json").write_text(
        json.dumps(spec, ensure_ascii=False), encoding="utf-8"
    )
    run(tmp_path, "annotate", "--create", "input.json", "-o", "source.dwg")
    return sha256((tmp_path / "source.dwg").read_bytes()).digest()


def test_move_opening_changes_only_matching_wall_ends(tmp_path):
    spec = json.loads((EXAMPLES / "apartment.json").read_text(encoding="utf-8"))
    # Shift all handles, reverse one detail line and preserve its direction.
    spec["entities"].insert(0, {"type": "line", "from": [-3, -2], "to": [-3, -1]})
    (detail,) = [e for e in spec["entities"] if e.get("from") == [2450, 60]]
    detail["from"], detail["to"] = detail["to"], detail["from"]
    fingerprint = prepare(tmp_path, spec)
    result = run(tmp_path, "eval", "--file", str(EXAMPLES / "relocate-opening.js"))[
        "result"
    ]
    receipt = result["receipt"]
    assert (
        receipt["readback_verified"]
        and receipt["published"]
        and not receipt["degraded"]
    )
    assert len(receipt["closed_world"]["modified"]) == 7
    assert (
        not receipt["closed_world"]["added"] and not receipt["closed_world"]["removed"]
    )
    js = "return cad.open('moved.dwg').decompile({include_hidden:true}).entities"
    entities = run(tmp_path, "eval", "--code", js)["result"]
    doors = sorted(e["at"] for e in entities if e.get("block") == "Door900")
    assert doors == [[4200, 180], [5950, 2230], [5950, 4620]]
    lines = [e for e in entities if e["type"] == "line" and e["layer"] == "WALL"]
    for y in (60, 120):
        assert sum([4200, y] in (e["from"], e["to"]) for e in lines) == 1
        assert sum([5100, y] in (e["from"], e["to"]) for e in lines) == 1
    assert any(e["from"] == [4200, 60] and e["to"] == [2450, 60] for e in lines)
    shapes = [
        e["points"]
        for e in entities
        if e["type"] == "polyline" and e["layer"] == "WALL"
    ]
    for x in (4200, 5100):
        assert sum([x, 180] in p and [x, 0] in p for p in shapes) == 1
    assert sha256((tmp_path / "source.dwg").read_bytes()).digest() == fingerprint


@pytest.mark.parametrize(
    "case,reason",
    [
        ("duplicate", "South door"),
        ("column", "obstruction"),
        ("detail", "wall detail"),
        ("units", "millimeters"),
        ("gap", "Right jamb"),
    ],
)
def test_unsafe_opening_edit_never_publishes(tmp_path, case, reason):
    spec = json.loads((EXAMPLES / "apartment.json").read_text(encoding="utf-8"))
    entities = spec["entities"]
    if case == "duplicate":
        entities.append(
            {"type": "insert", "layer": "DOOR", "block": "Door900", "at": [4900, 180]}
        )
    elif case == "column":
        entities.append(
            {"type": "rect", "layer": "FURN", "from": [4900, 200], "to": [5050, 360]}
        )
    elif case == "detail":
        spec["entities"] = [e for e in entities if e.get("from") != [2450, 60]]
    elif case == "units":
        spec["units"] = "m"
    else:
        (wall,) = [e for e in entities if e.get("from") == [4800, 0]]
        wall["from"][0] += 1
    fingerprint = prepare(tmp_path, spec)
    error = run(
        tmp_path, "eval", "--file", str(EXAMPLES / "relocate-opening.js"), success=False
    )
    assert reason in error["message"]
    assert not (tmp_path / "moved.dwg").exists()
    assert sha256((tmp_path / "source.dwg").read_bytes()).digest() == fingerprint


def test_partial_or_stale_opening_plan_can_be_retried(tmp_path):
    spec = json.loads((EXAMPLES / "apartment.json").read_text(encoding="utf-8"))
    fingerprint = prepare(tmp_path, spec)
    result = run(tmp_path, "eval", "--file", str(EXAMPLES / "relocate-opening.js"))[
        "result"
    ]
    receipt = result["receipt"]
    operations = result["operations"]
    modified = [op["handle_hex"] for op in operations]
    version = receipt["input_snapshot_version"]

    def replay(snapshot, targets, *, success):
        plan = {
            "snapshot_version": snapshot,
            "operations": operations,
            "expected_changes": {"modified": targets},
        }
        code = f'return cad.edit("source.dwg", {json.dumps(plan)}, "retry.dwg")'
        data = run(tmp_path, "eval", "--code", code, success=success)
        assert (tmp_path / "retry.dwg").exists() == success
        assert sha256((tmp_path / "source.dwg").read_bytes()).digest() == fingerprint
        return data

    stale = replay(receipt["snapshot_version"], modified, success=False)
    assert "InputChanged" in stale["message"]
    partial = replay(version, modified[:-1], success=False)
    assert "ExpectedChangesMismatch" in partial["message"]
    retried = replay(version, modified, success=True)["result"]
    assert (
        retried["readback_verified"]
        and retried["closed_world"] == receipt["closed_world"]
    )
