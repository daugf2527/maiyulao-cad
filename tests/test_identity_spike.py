"""Document identity spike harness: synthetic closure generator, percentiles, trace parsing,
the manual-only workflow, and a small CLI/MCP/relocation smoke run on the local binary
(MAIYULAO_CAD_BIN). Only 1 MiB closures are generated here; native timings come from the
manually dispatched identity-spike workflow."""
import json
import os
import sys
from pathlib import Path

import pytest

import identity_spike as spike

ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = ROOT / ".github" / "workflows" / "identity-spike.yml"
SUMMARY_KEYS = {
    "bin", "mode", "verb", "runs", "warmup", "verify_content", "closure_bytes", "wall_ms",
    "identity_us", "total_us", "identity_p50_ratio", "counts", "trace_present", "platform",
}
RELOCATE_KEYS = ("field", "relocated_equal", "child_edit_changed", "revert_restored", "values")


def _binary():
    binary = os.environ.get("MAIYULAO_CAD_BIN")
    assert binary, "Set MAIYULAO_CAD_BIN to the maiyulao-cad binary (e.g. the debug build)"
    return binary


# A stand-in for one maiyulao-cad subcommand. The harness runs `<bin> <subcommand> ...`; with
# --bin set to this Python interpreter and the working directory set to the script's directory,
# `python <subcommand>` runs the script. A daemon timer bounds its life even if nobody stops it.
FAKE_CHILD = """import os, sys, threading, time
timer = threading.Timer(20, os._exit, args=(0,))
timer.daemon = True
timer.start()
sys.stderr.write("fake child stderr marker\\n")
sys.stderr.flush()
{body}
"""


def _fake_child(tmp_path, monkeypatch, subcommand, body):
    (tmp_path / subcommand).write_text(FAKE_CHILD.format(body=body), encoding="utf-8")
    monkeypatch.chdir(tmp_path)
    monkeypatch.setattr(spike, "CHILD_TIMEOUT_S", 1)


def _closure(tmp_path, children=1):
    out = tmp_path / "closure"
    assert spike.main(["generate", "--out", str(out), "--total-mib", "1",
                       "--children", str(children)]) == 0
    return out


def test_generate_structure(tmp_path):
    out = _closure(tmp_path, children=2)
    host = (out / "host.dxf").read_bytes().decode("ascii")
    assert "\n70\n4\n" in host
    target = 2**20 / 2
    for i, name in enumerate(("child0.dxf", "child1.dxf")):
        # XREF block flag 70 = 4 and group 1 = child file name, then one INSERT per child
        assert f"\n2\nCHILD{i}\n70\n4\n" in host
        assert f"\n1\n{name}\n" in host
        assert f"\nINSERT\n8\n0\n2\nCHILD{i}\n" in host
        size = (out / name).stat().st_size
        assert abs(size - target) <= 0.01 * target, (name, size)
        lines = (out / name).read_bytes().decode("ascii").split("\n")
        assert lines[0] == "999" and len(lines[1]) == 200
        assert lines[-3:] == ["0", "EOF", ""]
    manifest = json.loads((out / "manifest.json").read_text(encoding="utf-8"))
    for key in ("host", "children", "replacement", "bytes"):
        assert key in manifest
    assert manifest["host"] == "host.dxf"
    assert manifest["children"] == ["child0.dxf", "child1.dxf"]
    assert manifest["bytes"] == {
        name: (out / name).stat().st_size
        for name in ("host.dxf", "child0.dxf", "child1.dxf", manifest["replacement"])
    }


def test_percentile_known_sequence():
    values = list(range(10, 0, -1))
    assert spike.percentile(values, 50) == pytest.approx(5.5, rel=1e-12)
    assert spike.percentile(values, 90) == pytest.approx(9.1, rel=1e-12)
    assert spike.percentile(values, 0) == 1 and spike.percentile(values, 100) == 10


def test_identity_p50_ratio_uses_ratio_of_p50s():
    # p50(identity_us) = 5 and p50(total_us) = 10, so the statistic is 0.5; the p50 of the
    # per-request ratios [0.1, 0.9, 0.05] would be 0.1 and must not be reported
    assert spike.identity_p50_ratio([1, 9, 5], [10, 10, 100]) == 0.5
    assert spike.percentile([i / t for i, t in zip([1, 9, 5], [10, 10, 100])], 50) == 0.1
    assert spike.identity_p50_ratio([], [10]) is None
    assert spike.identity_p50_ratio([1, 2], [0, 0]) is None


def test_parse_identity_summaries_inline():
    assert spike.TRACE_NODE == "identity.summary"
    assert spike.SUMMARY_FIELDS == (
        "verb", "transport", "identity_computes", "identity_cold_paths", "host_hashes",
        "child_hashes", "hashed_bytes", "stats", "xref_replays", "child_parses", "identity_us",
        "total_us",
    )
    data = {field: 0 for field in spike.SUMMARY_FIELDS}
    data.update(verb="query", transport="mcp", host_hashes=2)
    text = "\n".join([
        json.dumps({"ts_ms": 1, "tid": "ThreadId(1)", "node": "identity.summary", "data": data}),
        json.dumps({"ts_ms": 2, "tid": "ThreadId(1)", "node": "runtime.rayon", "data": data}),
        '{"ts_ms": 3, "tid": "ThreadId(1)", "node": "identity.summary", "data": {"verb"',
    ])
    found = spike.parse_identity_summaries(text)
    assert len(found) == 1
    assert set(found[0]) == set(spike.SUMMARY_FIELDS)
    assert found[0]["transport"] == "mcp" and found[0]["host_hashes"] == 2


def test_workflow_dispatch_only():
    import yaml

    text = WORKFLOW.read_text(encoding="utf-8")
    doc = yaml.safe_load(text)
    # PyYAML (YAML 1.1) reads the bare key `on` as the boolean True.
    triggers = doc.get("on", doc.get(True))
    assert isinstance(triggers, dict)
    assert set(triggers) == {"workflow_dispatch"}
    assert "inputs" in triggers["workflow_dispatch"]
    inputs = triggers["workflow_dispatch"]["inputs"]
    assert "sizes" in inputs and "runs" in inputs
    assert inputs["sizes"]["default"] == "8,32,64,128"
    assert inputs["runs"]["default"] == "30"
    assert "spike" in doc["jobs"]
    assert doc["jobs"]["spike"]["strategy"]["matrix"]["os"] == ["windows-latest", "ubuntu-latest"]
    for forbidden in ("push:", "pull_request", "schedule"):
        assert forbidden not in text


def test_smoke_cli_and_mcp(tmp_path):
    binary = _binary()
    closure = _closure(tmp_path)
    for mode in ("cli", "mcp"):
        out = tmp_path / f"summary-{mode}.json"
        assert spike.main(["run", "--bin", binary, "--closure", str(closure), "--mode", mode,
                           "--verb", "query", "--runs", "3", "--warmup", "1",
                           "--out", str(out)]) == 0
        text = out.read_text(encoding="utf-8")
        summary = json.loads(text)
        assert set(summary) == SUMMARY_KEYS
        assert (summary["mode"], summary["verb"], summary["runs"], summary["warmup"]) == (
            mode, "query", 3, 1)
        assert summary["bin"] == Path(binary).name
        assert str(tmp_path) not in text and str(Path(binary).resolve().parent) not in text
        assert set(summary["wall_ms"]) == {"p50", "p90"} and summary["wall_ms"]["p50"] > 0
        assert summary["trace_present"] is True
        assert set(summary["counts"]) == set(spike.SUMMARY_FIELDS[2:])
        traces = out.with_suffix(".trace.jsonl").read_text(encoding="utf-8")
        assert len(spike.parse_identity_summaries(traces)) == 4


def test_relocate_check_confirms_v2_identity(tmp_path):
    # The generated closure is an XREF closure: its doc_id is a v2 identity that survives the
    # relocation, changes with the child edit and comes back after the revert.
    binary = _binary()
    closure = _closure(tmp_path)
    out = tmp_path / "relocate.json"
    assert spike.main(["relocate-check", "--bin", binary, "--source", str(closure),
                       "--out", str(out)]) == 0
    text = out.read_text(encoding="utf-8")
    result = json.loads(text)
    for key in RELOCATE_KEYS:
        assert key in result
    assert result["field"] == "doc_id"
    values = result["values"]
    assert set(values) == {"a", "b", "edited", "restored"}
    assert values["a"].startswith("v2:") and values["edited"].startswith("v2:")
    assert values["b"] == values["a"] and values["restored"] == values["a"]
    assert values["edited"] != values["a"]
    for key in ("relocated_equal", "child_edit_changed", "revert_restored"):
        assert result[key] is True, key
    assert str(tmp_path) not in text


def test_relocate_check_custom_dest_has_git_boundary(tmp_path, monkeypatch):
    binary = _binary()
    closure = _closure(tmp_path)
    dest_a, dest_b = tmp_path / "da", tmp_path / "db" / "nested"
    original = spike.shutil.copytree
    copied = []

    def recording_copytree(src, dst, *args, **kwargs):
        # the discovery boundary must exist before anything is copied into the destination
        assert (Path(dst) / ".git").is_dir(), dst
        copied.append(Path(dst))
        return original(src, dst, *args, **kwargs)

    monkeypatch.setattr(spike.shutil, "copytree", recording_copytree)
    assert spike.main(["relocate-check", "--bin", binary, "--source", str(closure),
                       "--dest-a", str(dest_a), "--dest-b", str(dest_b)]) == 0
    assert copied == [dest_a, dest_b]
    for dest in (dest_a, dest_b):
        assert (dest / ".git").is_dir()
        assert (dest / "host.dxf").is_file()


def test_relocate_check_execution_failure_exits_2(tmp_path, capsys):
    empty = tmp_path / "empty"
    empty.mkdir()
    assert spike.main(["relocate-check", "--bin", _binary(), "--source", str(empty)]) == 2
    assert "source has no" in capsys.readouterr().err


def test_cli_requests_time_out_with_stderr_tail(tmp_path, monkeypatch, capsys):
    # A query that never finishes: both the timed CLI run and relocate-check stop at the timeout.
    closure = _closure(tmp_path)
    _fake_child(tmp_path, monkeypatch, "query", "time.sleep(30)")
    for argv in (
        ["run", "--bin", sys.executable, "--closure", str(closure), "--mode", "cli",
         "--runs", "1", "--warmup", "0"],
        ["relocate-check", "--bin", sys.executable, "--source", str(closure)],
    ):
        assert spike.main(argv) == 2, argv[0]
        err = capsys.readouterr().err
        assert "query timed out after 1 s" in err, argv[0]
        assert "fake child stderr marker" in err, argv[0]


def test_mcp_reply_times_out_with_stderr_tail(tmp_path, monkeypatch, capsys):
    # A server that reads requests until EOF and never answers.
    closure = _closure(tmp_path)
    _fake_child(tmp_path, monkeypatch, "mcp", "for _ in sys.stdin:\n    pass")
    assert spike.main(["run", "--bin", sys.executable, "--closure", str(closure),
                       "--mode", "mcp", "--runs", "1", "--warmup", "0"]) == 2
    err = capsys.readouterr().err
    assert "MCP server sent no reply to initialize within 1 s" in err
    assert "fake child stderr marker" in err


def test_mcp_exit_reports_stderr_tail(tmp_path, monkeypatch, capsys):
    # A server that reads the initialize request and exits without answering.
    closure = _closure(tmp_path)
    _fake_child(tmp_path, monkeypatch, "mcp", "sys.stdin.readline()\nsys.exit(3)")
    assert spike.main(["run", "--bin", sys.executable, "--closure", str(closure),
                       "--mode", "mcp", "--runs", "1", "--warmup", "0"]) == 2
    err = capsys.readouterr().err
    assert "MCP server closed stdout before answering initialize" in err
    assert "fake child stderr marker" in err
