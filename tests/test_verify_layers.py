"""Regression checks for verification status, coverage and isolation."""
import json
import sys
import threading

import pytest
import verify_layers as gate


@pytest.mark.parametrize("body,rc,expected", [
    ("", 0, "failed"),
    ('<testcase name="a"/>', 1, "failed"),
    ('<testcase name="a"/><testcase name="a"/>', 0, "failed"),
    ('<testcase name="a"><skipped message="no reference"/></testcase>', 0, "incomplete"),
    ('<testcase name="a"><failure/></testcase>', 0, "failed"),
    ('<testcase name="a"/>', 0, "passed"),
])
def test_report_status(tmp_path, body, rc, expected):
    xml = tmp_path / "suite.xml"
    xml.write_text(f'<testsuite tests="{body.count("<testcase")}">{body}</testsuite>')
    assert gate.read_results(xml, rc)["status"] == expected


def test_one_failure_does_not_hide_other_layers(tmp_path, monkeypatch):
    called = []

    def run(name, selectors, directory, env, timeout):
        called.append(name)
        return {"status": "failed" if name == "runtime" else "passed", "cases": []}

    monkeypatch.setattr(gate, "run_layer", run)
    monkeypatch.setattr(gate.subprocess, "check_output", lambda *a, **kw: b'{"ok":true,"build_id":"test"}')
    monkeypatch.setattr(sys, "argv", ["verify_layers", "--out", str(tmp_path)])
    assert gate.main() == 1
    assert called == list(gate.SUITES)
    report = json.loads(next(tmp_path.glob("*/summary.json")).read_text())
    assert report["status"] == "failed"
    assert report["layers"]["independent"]["status"] == "passed"


def test_parallel_layers_use_isolated_environments(tmp_path, monkeypatch):
    seen = {}
    started = threading.Barrier(3, timeout=2)

    def run(name, selectors, directory, env, timeout):
        started.wait()
        seen[name] = dict(env)
        return {"status": "passed", "cases": []}

    monkeypatch.setattr(gate, "run_layer", run)
    monkeypatch.setattr(gate.subprocess, "check_output", lambda *a, **kw: b'{"ok":true,"build_id":"test"}')
    monkeypatch.setattr(sys, "argv", [
        "verify_layers", "--parallel", "--jobs", "3", "--layer", "runtime", "--layer", "contract",
        "--layer", "independent",
        "--out", str(tmp_path),
    ])
    assert gate.main() == 0
    assert set(seen) == {"runtime", "contract", "independent"}
    assert seen["independent"]["CAD_LENGTH_TRACE"].endswith("length_trace")
    assert all("CAD_LENGTH_TRACE" not in env for name, env in seen.items() if name != "independent")


def test_unique_evidence_assignments():
    selectors = [selector for suite in gate.SUITES.values() for selector in suite]
    assert len(set(selectors)) == len(selectors)
    assert all("snapshot" not in s or "pagination" in s for s in gate.SUITES["independent"])
