"""Public Model-space regression cases, also run in the existing CLI pytest job."""

import json
import subprocess
import sys
from collections import Counter
from pathlib import Path

import cad_compare as compare
import cad_regression as suite
import cad_repro as repro
import common
import pdf_entity_audit as audit
import pikepdf
import pytest


def test_same_count_different_part_and_disappeared_paint():
    previous = {
        "parts": {"a": [1, 0, False], "b": [1, 1, True], "c": [1, 0, False]},
        "geometry": {},
    }
    current = {
        "parts": {"a": [1, 1, True], "b": [1, 0, False], "d": [1, 0, False]},
        "geometry": {},
    }
    diff = compare.diff_parts(previous, current)
    assert diff["new_missing"] == ["b", "d"]
    assert diff["lost_paint"] == ["c"]
    assert diff["returned"] == ["a"]
    assert diff["persistent"] == 0


def test_ambiguous_results_and_lost_geometry_never_pass():
    a = {
        "parts": {"a": [1, 0, False], "b": [1, 2, True]},
        "geometry": {"b": {"length": [1, 1]}},
    }
    b = {"parts": {"a": [1, 1, False], "b": [1, 1, True]}, "geometry": {}}
    change = compare.diff_parts(a, b)
    assert not change["returned"]
    assert change["ambiguous_return"] == ["a"]
    assert change["geometry_changed"] == change["changed_output"] == ["b"]


def test_control_must_return_same_target_and_same_failure():
    code = repro.CODES[2]
    original = {
        "unsupported_shadings": 1,
        "unsupported_patterns": 0,
        "returned": False,
        "source_entities": 0,
    }
    solid = {
        "unsupported_shadings": 0,
        "unsupported_patterns": 0,
        "returned": True,
        "source_entities": 1,
    }
    checks = {"original": original, "solid": solid}
    assert repro.confirmed({code: 3}, code, checks)
    assert not repro.confirmed({code: 0}, code, checks)
    assert not repro.confirmed(
        {code: 3}, code, {"original": original, "solid": original}
    )
    assert not repro.confirmed(
        {code: 3},
        code,
        {"original": dict(original, unsupported_patterns=1), "solid": solid},
    )
    old = {
        "cases": [
            {
                "confirmed": True,
                "key": ["a", "HATCH", 0],
                "signal": code,
                "checks": checks,
            }
        ]
    }
    current = {"replay": {code: {"original": solid, "solid": solid}}}
    assert (
        compare.check_controls(old, current, {"returned": []})[code] == "isolated_only"
    )
    assert (
        compare.check_controls(old, current, {"returned": ["a/HATCH/0"]})[code]
        == "identity_restored"
    )


def test_reducer_rejects_dependent_or_multiple_paints():
    with pikepdf.new() as doc:

        def parse(commands):
            content = (
                b"/Origin <<>> BDC q 1 0 0 1 0 0 cm /Pattern cs /p scn "
                + commands
                + b" Q EMC"
            )
            return repro.pattern_segment(
                pikepdf.parse_content_stream(doc.make_stream(content))
            )

        assert parse(b"0 0 1 1 re f*") == "/p"
        assert parse(b"/a gs 0 0 1 1 re f*") is None
        assert parse(b"0 0 1 1 re f 1 1 2 2 re f") is None


def test_corrupt_or_partial_baseline(tmp_path):
    suite.save(tmp_path / "run.json", {"schema": 1, "complete": False, "files": {}})
    with pytest.raises(ValueError):
        compare.load_run(tmp_path)
    base = tmp_path / repro.CODES[1]
    base.mkdir()
    (base / "original.pdf").write_bytes(b"wrong")
    case = {
        "signal": repro.CODES[1],
        "confirmed": True,
        "hashes": {"original": "missing"},
    }
    with pytest.raises(ValueError, match="Modified baseline"):
        suite.replay_previous(None, None, tmp_path, {"cases": [case]})


def test_interrupted_and_truncated_are_not_results(tmp_path):
    rec = {"errors": {}}
    with suite.stage(rec, "audit"):
        raise audit.TruncatedImport("partial")
    with suite.stage(rec, "edit"):
        raise subprocess.TimeoutExpired("cli", 1)
    assert set(rec["errors"]) == {"import", "edit"}
    diff = compare.compare(
        {"old": rec, "same": rec}, {"new": rec, "same": rec}, tmp_path, tmp_path
    )
    assert all(item["incomplete"] for item in diff.values())
    assert diff["old"]["reason"] == "not_run"
    assert diff["new"]["reason"] == "added"


def test_edit_guards():
    ok = {
        "published": True,
        "readback_verified": True,
        "degraded": False,
        "lossy_entities_count": 0,
        "omitted_arch_records": 0,
    }
    assert repro.strict_edit(ok)
    for field, value in ok.items():
        assert not repro.strict_edit({**ok, field: not value})


def test_real_dwg_repeat_and_missing_file(tmp_path):
    cmd = [
        sys.executable,
        str(Path(suite.__file__)),
        "--bin",
        common.cad_bin(),
        "--fail-on-loss",
    ]
    source = common.REPO / "tests" / "fixtures" / "synthetic_parity_ac1032.dwg"
    files = [source, common.PUBLIC_DIR / "lineweights.dwg"]
    base = tmp_path / "base"
    fresh = tmp_path / "fresh"
    subprocess.run([*cmd, "--out", base, *files, source], check=True, timeout=120)
    data = compare.load_run(base)
    assert {rec["format"] for rec in data.values()} == {"AC1032", "AC1021"}
    assert len(data) == 2
    # Lock the observed public fixture counts across builds, even if the same
    # omission occurs on both invocations of this candidate.
    expected = {"AC1032": (8, 8, 7), "AC1021": (94, 94, 95)}
    for rec in data.values():
        assert (
            tuple(rec["trace"][k] for k in ("marks", "imports", "contributions"))
            == expected[rec["format"]]
        )
        assert rec["edit"]["length"] == 5
    subprocess.run(
        [*cmd, "--out", fresh, "--baseline", base, *files], check=True, timeout=120
    )
    assert all(
        not d["review"] for d in json.loads((fresh / "diff.json").read_text()).values()
    )
    miss = tmp_path / "miss"
    result = subprocess.run(
        [*cmd, "--out", miss, "--baseline", base, source], check=False, timeout=120
    )
    assert result.returncode == 2
    assert (
        json.loads((miss / "diff.json").read_text())[suite.digest(files[1])]["reason"]
        == "not_run"
    )


def test_report_does_not_extrapolate_one_control():
    row = {
        "id": "a",
        "handle": "A",
        "parts": [
            {"part": i, "issues": ["paint_not_imported"], "pdf": {"kind": "HATCH"}}
            for i in range(2)
        ],
    }
    cases = [
        {
            "key": ["a", "HATCH", 1],
            "signal": "unsupported_patterns",
            "function": repro.BRANCH,
            "confirmed": True,
        }
    ]
    result = list(suite.findings({"entities": [row]}, cases))
    assert [r["verified"] for r in result] == [False, True]


def test_lost_paint_is_not_a_reproduced_failure():
    code = repro.CODES[1]
    checks = {
        "solid": {"returned": True, code: 0, repro.CODES[2]: 0},
        "original": {"returned": False},
    }
    old = {
        "cases": [
            {
                "confirmed": True,
                "key": ["a", "HATCH", 0],
                "signal": code,
                "checks": checks,
            }
        ]
    }
    delta = {"lost_paint": ["a/HATCH/0"], "returned": [], "ambiguous_return": []}
    assert (
        compare.check_controls(old, {"replay": {code: checks}}, delta)[code]
        == "changed_failure"
    )


def _journal(n, *, cap=None, drop_import=None, suppressed=None, end_fields=True):
    """Synthetic model.jsonl rows and audit data for n LINE entities (#877).

    cap keeps the first `cap` events of each stage and reports the rest in trace.end,
    as the runtime does. drop_import removes one written event without reporting it.
    """
    data, rows, dropped = {"entities": []}, [], Counter()
    for stage in ("pdf.mark", "pdf.import", "measure.contribution", "render.placement"):
        for i in range(n):
            if cap is not None and i >= cap:
                dropped[stage] += 1
                continue
            if stage == "pdf.import" and i == drop_import:
                continue
            uid = f"{i:032x}"
            detail = {
                "pdf.mark": {"part": 0, "kind": "LINE"},
                "pdf.import": {
                    "part": 0,
                    "kind": "LINE",
                    "handle": f"{i + 64:X}",
                    "lineage_id": f"{i:032X}",
                },
                "measure.contribution": {"reason": "line"},
                "render.placement": {},
            }[stage]
            rows.append(
                {
                    "node": "trace.entity",
                    "data": {"stage": stage, "source": uid, "detail": detail},
                }
            )
    for i in range(n):
        data["entities"].append(
            {
                "id": f"{i:032x}",
                "parts": [
                    {
                        "part": 0,
                        "pdf": {"kind": "LINE", "spans": 1},
                        "outputs": [
                            {
                                "origin_kind": "LINE",
                                "handle": f"{i + 64:X}",
                                "lineage_id": f"{i:032X}",
                            }
                        ],
                    }
                ],
            }
        )
    by_stage = dict(dropped) if suppressed is None else suppressed
    end = {"ok": True}
    if end_fields:
        end["trace_entity_suppressed"] = sum(by_stage.values())
        end["trace_entity_suppressed_by_stage"] = by_stage
    rows.append({"node": "trace.end", "data": end})
    measure = {"basis": {"by_reason": {"line": {"count": n}}}}
    return rows, data, measure


def test_cap_boundary_reconciles_complete_journals_exactly():
    # 256 entities fit under the production cap, 257 are recorded in full.
    for n, cap in ((256, 256), (257, None)):
        rows, data, measure = _journal(n, cap=cap)
        assert suite.reconcile(rows, data, measure) == {
            "marks": n,
            "imports": n,
            "contributions": n,
        }


def test_capped_journal_is_incomplete_with_stage_and_count_never_a_mismatch():
    rows, data, measure = _journal(257, cap=256)
    with pytest.raises(suite.IncompleteTrace) as caught:
        suite.reconcile(rows, data, measure)
    assert caught.value.suppressed == {
        "measure.contribution": 1,
        "pdf.import": 1,
        "pdf.mark": 1,
        "render.placement": 1,
    }
    assert "pdf.import=1" in str(caught.value)
    assert isinstance(caught.value, repro.ERRORS)
    rec = {"errors": {}}
    with suite.stage(rec, "trace"):
        suite.reconcile(rows, data, measure)
    assert rec["errors"]["trace"]["type"] == "IncompleteTrace"
    assert rec["errors"]["trace"]["suppressed"]["pdf.mark"] == 1


def test_drop_in_an_unreconciled_stage_still_withholds_a_verdict():
    rows, data, measure = _journal(10, suppressed={"render.placement": 3})
    with pytest.raises(suite.IncompleteTrace, match="render.placement=3"):
        suite.reconcile(rows, data, measure)


def test_real_missing_event_in_a_full_journal_is_still_a_mismatch():
    for n in (256, 257):
        rows, data, measure = _journal(n, drop_import=n - 1)
        with pytest.raises(ValueError, match="identity mismatch") as caught:
            suite.reconcile(rows, data, measure)
        assert not isinstance(caught.value, suite.IncompleteTrace)
    rows, data, measure = _journal(257)
    measure["basis"]["by_reason"]["line"]["count"] = 256
    with pytest.raises(ValueError, match="Contribution trace mismatch"):
        suite.reconcile(rows, data, measure)


def test_journal_that_does_not_state_its_drops_or_failed_is_not_a_result():
    rows, data, measure = _journal(3, end_fields=False)
    with pytest.raises(ValueError, match="does not state dropped"):
        suite.reconcile(rows, data, measure)
    rows, data, measure = _journal(3)
    rows[-1]["data"]["ok"] = False
    with pytest.raises(ValueError, match="Failed trace request"):
        suite.reconcile(rows, data, measure)


def test_traced_calls_ask_for_a_full_entity_record(tmp_path):
    env = suite.traced(tmp_path / "model.jsonl")
    assert env[suite.TRACE] == str(tmp_path / "model.jsonl")
    assert env[suite.TRACE_ENTITY_LIMIT] == "full"


def test_line_drawings_across_the_entity_cap_pass(tmp_path):
    """#877: 256 and 257 LINE drawings both reconcile against the built CLI."""
    binary = common.cad_bin()
    script = (
        "for(const n of [256,257]){const d=new cad.Drawing({units:'mm'});"
        "for(let i=0;i<n;i++) d.line(0,i,100,i);"
        "d.save('lines'+n+'.dwg');d.close();} return true;"
    )
    audit.cli(binary, "eval", "--workspace", tmp_path, "--code", script)
    files = [tmp_path / f"lines{n}.dwg" for n in (256, 257)]
    out = tmp_path / "out"
    result = subprocess.run(
        [
            sys.executable,
            str(Path(suite.__file__)),
            "--bin",
            binary,
            "--out",
            out,
            "--fail-on-loss",
            *files,
        ],
        check=False,
        timeout=300,
    )
    data = compare.load_run(out)
    assert result.returncode == 0, {k: v["errors"] for k, v in data.items()}
    totals = sorted(
        tuple(rec["trace"][k] for k in ("marks", "imports", "contributions"))
        for rec in data.values()
    )
    assert totals == [(256, 256, 256), (257, 257, 257)]
