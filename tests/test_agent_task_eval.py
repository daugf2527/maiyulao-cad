"""Offline checks for the L4 agent-in-the-loop runner (scripts/eval/agent_task_eval.py).

The replay fixtures under tests/fixtures/agent_task_replay/ are hand-written synthetic
recordings shaped like ``claude -p --output-format stream-json`` events. They are not
real model output and say nothing about model quality; they only exercise the runner's
parsing, grading and aggregation. No test here starts a model or the claude CLI: the
live backend is covered with a fake subprocess.
"""

from __future__ import annotations

import json
import subprocess
from pathlib import Path

import ezdxf
import pytest

import agent_task_eval as ate

ROOT = Path(__file__).resolve().parents[1]
REPLAY = ROOT / "tests" / "fixtures" / "agent_task_replay"
HISTORY = ROOT / "scripts" / "eval" / "history.jsonl"
SUMMARY_KEYS = {
    "layer", "split", "tasks", "repeats", "accuracy_mean", "accuracy_median", "bootstrap95",
    "tool_calls_mean", "tokens_mean", "wrong_tool_rate", "is_error_calls", "incomplete_runs",
    "model", "system_prompt_sha256", "tool_list_sha256", "binary_sha256", "backend",
}
READ_ONLY_IDS = "L4-DEV-001,L4-DEV-002,L4-DEV-003"


def _transcript(task_id: str, rep: int) -> list[str]:
    for line in (REPLAY / "transcripts.jsonl").read_text(encoding="utf-8").splitlines():
        record = json.loads(line)
        if record["task_id"] == task_id and record["rep"] == rep:
            return [json.dumps(event, ensure_ascii=False) for event in record["events"]]
    raise KeyError((task_id, rep))


def _task(task_id: str) -> dict:
    (task,) = ate.load_tasks(ate.DEFAULT_TASKS, "dev", [task_id])
    return task


def test_parse_stream_counts_tools_errors_tokens():
    parsed = ate.parse_stream(_transcript("L4-DEV-003", 0))
    assert parsed["tool_calls"] == ["cad_query", "cad_query"]
    assert parsed["is_error_calls"] == 1
    assert parsed["input_tokens"] == 2500 + 12000 + 1000
    assert parsed["output_tokens"] == 260
    assert parsed["result_is_error"] is False
    assert ate.extract_answer(parsed["final_text"]) == 25

    failed = ate.parse_stream(_transcript("L4-DEV-003", 1))
    assert failed["result_is_error"] is True and failed["final_text"] is None

    with pytest.raises(ValueError):
        ate.parse_stream(['{"type":"system"}', "not json"])
    with pytest.raises(ValueError):
        ate.parse_stream(['{"type":"system","subtype":"init"}'])


def test_wrong_tool_rate_and_first_tool():
    task = _task("L4-DEV-002")
    assert "cad_render" not in task["acceptable_tools"]
    parsed = ate.parse_stream(_transcript("L4-DEV-002", 0))
    run = ate.score_run(task, parsed, True, 200000, rep=0, model="m")
    assert run["first_tool"] == "cad_render"
    assert run["wrong_tool_calls"] == 1
    assert run["tool_calls"] == ["cad_render", "cad_query"]
    assert run["completed"] is True and run["correct"] is True
    assert run["arm"] == "mcp_core" and run["model"] == "m" and run["rep"] == 0

    summary = ate.summarize([run], {"split": "dev", "repeats": 1, "backend": "replay"})
    assert summary["wrong_tool_rate"] == 0.5
    assert ate.summarize([], {})["wrong_tool_rate"] == 0.0


def test_token_cap_marks_incomplete():
    task = _task("L4-DEV-001")
    parsed = ate.parse_stream(_transcript("L4-DEV-001", 1))
    assert parsed["input_tokens"] + parsed["output_tokens"] == 212000
    answer = ate.extract_answer(parsed["final_text"])
    assert ate.grade(task, answer, ROOT) is True
    capped = ate.score_run(task, parsed, True, 200000)
    assert capped["completed"] is False and capped["correct"] is False
    roomy = ate.score_run(task, parsed, True, 212000)
    assert roomy["completed"] is True and roomy["correct"] is True


def test_bootstrap_is_deterministic():
    per_task = {"a": 1.0, "b": 0.0, "c": 1.0, "d": 0.6, "e": 0.4, "f": 0.8}
    first = ate.bootstrap_ci(per_task, seed=7)
    assert first == ate.bootstrap_ci(per_task, seed=7)
    lo, hi = first
    mean = sum(per_task.values()) / len(per_task)
    assert 0.0 <= lo <= mean <= hi <= 1.0
    assert ate.bootstrap_ci({"a": 1.0, "b": 1.0}, seed=7) == [1.0, 1.0]
    with pytest.raises(ValueError):
        ate.bootstrap_ci({}, seed=7)


def test_grade_answer_kinds():
    assert ate.extract_answer("说明\nANSWER: [\"A-104\"]\n") == ["A-104"]
    assert ate.extract_answer("ANSWER: 4\n后记") is None
    assert ate.extract_answer("ANSWER: not-json") is None
    assert ate.extract_answer(None) is None

    exact_num = _task("L4-DEV-001")
    assert ate.grade(exact_num, 4.0, ROOT) and ate.grade(exact_num, 4, ROOT)
    assert not ate.grade(exact_num, "4x", ROOT) and not ate.grade(exact_num, True, ROOT)
    exact_str = _task("L4-DEV-002")
    assert ate.grade(exact_str, "  FROZEN_LAYER_HIDDEN ", ROOT)
    assert not ate.grade(exact_str, "ROOM_101", ROOT)
    approx = _task("L4-DEV-006")
    assert ate.grade(approx, 1500.4, ROOT) and not ate.grade(approx, 1500.6, ROOT)
    assert not ate.grade(approx, None, ROOT)
    as_set = _task("L4-DEV-004")
    assert ate.grade(as_set, ["EQ-02-MIR", "EQ-01", "EQ-01"], ROOT)
    assert not ate.grade(as_set, ["EQ-01"], ROOT) and not ate.grade(as_set, "EQ-01", ROOT)
    empty = _task("L4-DEV-030")
    assert ate.grade(empty, [], ROOT) and not ate.grade(empty, ["A-104"], ROOT)


def test_edit_grade_reads_ezdxf_output(tmp_path):
    task = _task("L4-DEV-023")
    assert task["grade"]["select"] == "ATTRIB:NUMBER"
    assert ate.grade(task, task["answer"]["value"], tmp_path) is False  # output missing

    def write(numbers: list[str], name=task["grade"]["output"]) -> None:
        doc = ezdxf.new("R2010")
        block = doc.blocks.new(name="DOOR")
        block.add_attdef("NUMBER", insert=(0, 0), text="")
        msp = doc.modelspace()
        for i, number in enumerate(numbers):
            msp.add_blockref("DOOR", (i * 1000, 0)).add_attrib("NUMBER", number, insert=(i * 1000, 0))
        msp.add_text("D-99", dxfattribs={"insert": (0, -500)})  # plain TEXT is not an ATTRIB
        doc.saveas(tmp_path / name)

    original = ["D-01", "D-02", "D-03", "D-04", "D-05", "D-06"]
    expected = ["D-01", "D-02", "D-13", "D-04", "D-05", "D-06"]
    write(original, "door-array.dxf")
    write(expected)
    assert ate.grade(task, None, tmp_path) is True  # the runner scores the report separately
    for wrong in (expected + ["D-01"], ["D-13", "D-02", "D-01", *expected[3:]]):
        write(wrong)
        assert not ate.grade(task, None, tmp_path)
    write(original + ["D-01"], "door-array.dxf")
    write(expected + ["D-01"])
    assert ate.grade(task, None, tmp_path)
    write(expected)
    assert not ate.grade(task, None, tmp_path)
    write(original)
    assert ate.grade(task, task["answer"]["value"], tmp_path) is False


def test_text_edit_protects_original_and_unrelated_entities(tmp_path):
    task = _task("L4-DEV-026")
    source = tmp_path / "torture_master.dxf"
    output = tmp_path / task["grade"]["output"]
    doc = ezdxf.readfile(ROOT / task["files"][0])
    doc.saveas(source)
    digest = ate._sha256_file(source)
    target = next(e for e in doc.modelspace().query("TEXT") if e.dxf.text == "ROOM_101")
    target.dxf.text = "ROOM_102"
    doc.saveas(output)
    assert ate.grade(task, None, tmp_path, source_hash=digest)
    doc.modelspace().add_line((0, 0), (1, 2))
    doc.saveas(output)
    assert not ate.grade(task, None, tmp_path, source_hash=digest)
    target.dxf.text = "ROOM_101"
    doc.saveas(source)
    assert ate.grade(task, None, tmp_path)
    assert not ate.grade(task, None, tmp_path, source_hash=digest)


def test_edit_runner_checks_drawing_and_report_separately(tmp_path, monkeypatch):
    task = _task("L4-DEV-026")
    attempts = iter([(True, False), (False, True), (True, True)])

    def fake_runner(prompt, workspace, *args, **kwargs):
        edit, report = next(attempts)
        if edit:
            doc = ezdxf.readfile(workspace / "torture_master.dxf")
            target = next(e for e in doc.modelspace().query("TEXT") if e.dxf.text == "ROOM_101")
            target.dxf.text = "ROOM_102"
            doc.saveas(workspace / task["grade"]["output"])
        parsed = ate.parse_stream(_transcript("L4-DEV-001", 0))
        parsed["final_text"] = "ANSWER: " + json.dumps(task["answer"]["value"] if report else [])
        return parsed, None

    monkeypatch.setattr(ate, "run_claude_compiler", fake_runner)
    monkeypatch.setattr(ate, "live_tool_list", lambda cli: [])
    monkeypatch.setattr(ate, "compiler_system_prompt", lambda backend, cli: "test")
    monkeypatch.setattr(ate, "claude_version", lambda: "test")
    assert ate.main(["--backend", "claude-cli", "--model", "test", "--cli", __file__,
                     "--task-ids", task["id"], "--repeats", "3", "--out", str(tmp_path)]) == 0
    rows = [json.loads(line) for line in (tmp_path / "runs.jsonl").read_text().splitlines()]
    assert [(r["drawing_ok"], r["answer_ok"], r["correct"]) for r in rows] == [
        (True, False, False), (False, True, False), (True, True, True)]


def test_reliability_needs_all_distinct_repeats():
    parsed = ate.parse_stream(_transcript("L4-DEV-002", 0))
    runs = [ate.score_run(_task(task), parsed, good, 200000, rep=rep)
            for task in ("L4-DEV-001", "L4-DEV-002")
            for rep, good in enumerate((True, task == "L4-DEV-001"))]
    meta = {"repeats": 2}
    runs[-1]["infra_error"] = True
    summary = ate.summarize(runs, meta)
    assert summary["accuracy_mean"] == 0.75 and summary["pass_power_k"] == 0.5
    assert summary["infra_error_runs"] == 1
    assert ate.summarize(runs[:-1], meta)["pass_power_k"] is None
    assert ate.summarize(runs[:-1] + [runs[-2]], meta)["pass_power_k"] is None


def test_replay_end_to_end(tmp_path, monkeypatch):
    for key in ("CAD_BIN", "MAIYULAO_CAD_BIN", "CADPEEK_CLI_BIN"):
        monkeypatch.delenv(key, raising=False)
    before = HISTORY.read_bytes()
    out = tmp_path / "out"
    rc = ate.main(["--backend", "replay", "--arm", "mcp_core", "--replay-dir", str(REPLAY), "--task-ids", READ_ONLY_IDS,
                   "--repeats", "1", "--out", str(out), "--cli", str(tmp_path / "absent-cli")])
    assert rc == 0
    summary = json.loads((out / "summary.json").read_text(encoding="utf-8"))
    assert SUMMARY_KEYS <= summary.keys()
    assert summary["layer"] == "L4 agent-in-the-loop" and summary["backend"] == "replay"
    assert summary["tasks"] == 3 and summary["repeats"] == 1
    assert summary["accuracy_mean"] == 1.0 and summary["incomplete_runs"] == 0
    assert summary["is_error_calls"] == 1 and summary["wrong_tool_rate"] == 0.2
    assert summary["binary_sha256"] is None  # no binary at the given path
    tools = json.loads((REPLAY / "tools_list.json").read_text(encoding="utf-8"))["tools"]
    assert summary["tool_list_sha256"] == ate.tools_sha256(tools)
    runs = [json.loads(l) for l in (out / "runs.jsonl").read_text(encoding="utf-8").splitlines()]
    assert [r["task_id"] for r in runs] == READ_ONLY_IDS.split(",")

    out2 = tmp_path / "out2"
    assert ate.main(["--backend", "replay", "--arm", "mcp_core", "--replay-dir", str(REPLAY), "--task-ids", READ_ONLY_IDS,
                     "--repeats", "2", "--out", str(out2), "--cli", str(tmp_path / "absent-cli")]) == 0
    summary2 = json.loads((out2 / "summary.json").read_text(encoding="utf-8"))
    assert summary2["accuracy_mean"] == 0.5 and summary2["accuracy_median"] == 0.5
    assert summary2["pass_power_k"] == 0.0
    assert summary2["incomplete_runs"] == 2
    assert HISTORY.read_bytes() == before


def test_replay_missing_record_fails(tmp_path, capsys):
    rc = ate.main(["--backend", "replay", "--arm", "mcp_core", "--replay-dir", str(REPLAY), "--task-ids", "L4-DEV-005",
                   "--repeats", "1", "--out", str(tmp_path / "out")])
    assert rc == 1
    assert "L4-DEV-005" in capsys.readouterr().err


def test_project_task_materializes_synthetic_set(tmp_path):
    task = _task("L4-DEV-030")
    files = ate.materialize(task, tmp_path, "unused-cli")
    assert files and all(p.suffix == ".dxf" and p.is_file() for p in files)
    assert (tmp_path / ".git").is_dir()
    prompt = ate.render_prompt(task, files, tmp_path)
    assert str(tmp_path.resolve()) in prompt and all(str(p) in prompt for p in files)
    assert "ANSWER:" in prompt and "cad_" not in prompt


def test_claude_cli_backend_builds_command(tmp_path, monkeypatch):
    calls = []

    def fake_run(argv, **kwargs):
        calls.append((argv, kwargs))
        return subprocess.CompletedProcess(argv, 0, "\n".join(_transcript("L4-DEV-001", 0)) + "\n", "")

    monkeypatch.setenv("MAIYULAO_PROBE", "1")
    monkeypatch.setenv("CADPEEK_PROBE", "1")
    monkeypatch.setattr(ate.subprocess, "run", fake_run)
    parsed, error = ate.run_claude("提示", tmp_path, "/opt/cad", "model-x", 30, 1.5)
    assert error is None and parsed["tool_calls"] == ["cad_inspect"]
    (argv, kwargs), = calls
    assert argv[:3] == ["claude", "-p", "提示"]
    flag = lambda name: argv[argv.index(name) + 1]  # noqa: E731
    assert flag("--output-format") == "stream-json" and "--verbose" in argv
    assert flag("--model") == "model-x" and "--strict-mcp-config" in argv
    assert flag("--tools") == "" and flag("--allowedTools") == "mcp__maiyulao-cad"
    assert flag("--append-system-prompt") == ate.SYSTEM_PROMPT
    assert flag("--max-budget-usd") == "1.5"
    config = json.loads(Path(flag("--mcp-config")).read_text(encoding="utf-8"))
    assert config == {"mcpServers": {"maiyulao-cad": {
        "command": "/opt/cad", "args": ["mcp", "--workspace", str(tmp_path)], "env": {}}}}
    assert kwargs["cwd"] == tmp_path and kwargs["timeout"] == 30
    assert not [k for k in kwargs["env"] if k.startswith(("CADPEEK_", "MAIYULAO_"))]


def test_claude_cli_timeout_marks_incomplete(tmp_path, monkeypatch):
    def fake_run(argv, **kwargs):
        raise subprocess.TimeoutExpired(argv, kwargs["timeout"])

    monkeypatch.setattr(ate.subprocess, "run", fake_run)
    parsed, error = ate.run_claude("提示", tmp_path, "/opt/cad", "model-x", 5, None)
    assert "timeout" in error
    run = ate.score_run(_task("L4-DEV-001"), parsed, False, 200000)
    assert run["completed"] is False and run["correct"] is False


def test_append_history_requires_live_backend(tmp_path, capsys):
    with pytest.raises(SystemExit) as exc:
        ate.main(["--backend", "replay", "--replay-dir", str(REPLAY), "--append-history",
                  "--out", str(tmp_path)])
    assert exc.value.code == 2
    assert "--append-history requires a live backend" in capsys.readouterr().err


def test_holdout_deferred(tmp_path, capsys):
    with pytest.raises(SystemExit):
        ate.main(["--backend", "replay", "--arm", "mcp_core", "--replay-dir", str(REPLAY), "--split", "holdout",
                  "--out", str(tmp_path)])
    assert "holdout split is deferred" in capsys.readouterr().err
    with pytest.raises(ValueError, match="holdout split is deferred"):
        ate.load_tasks(ate.DEFAULT_TASKS, "holdout", None)


def test_not_wired_into_ci():
    assert "agent_task_eval" not in (ROOT / "scripts" / "eval" / "ci_gate.py").read_text(encoding="utf-8")
    workflows = sorted((ROOT / ".github" / "workflows").glob("*.y*ml"))
    assert workflows
    for path in workflows:
        assert "agent_task_eval" not in path.read_text(encoding="utf-8"), path.name


# --- code_js arm (exp/agent-compiler A/B) -------------------------------------------------


def test_code_arm_requires_live_backend(tmp_path, capsys):
    with pytest.raises(SystemExit) as exc:
        ate.main(["--backend", "replay", "--replay-dir", str(REPLAY), "--arm", "code_js",
                  "--out", str(tmp_path)])
    assert exc.value.code == 2
    assert "--arm code_js requires the claude-cli backend" in capsys.readouterr().err


def test_score_run_code_arm_counts_only_code_tools_as_acceptable():
    parsed = {"tool_calls": ["Read", "Write", "Bash", "WebFetch"], "is_error_calls": 0,
              "input_tokens": 10, "output_tokens": 5, "final_text": "ANSWER: 1", "result_is_error": False}
    run = ate.score_run(_task("L4-DEV-001"), parsed, True, 200000, arm=ate.CODE_ARM)
    assert run["arm"] == "code_js" and run["wrong_tool_calls"] == 2 and run["correct"] is True
    assert ate.score_run(_task("L4-DEV-001"), parsed, True, 200000)["arm"] == "mcp_core"
    bypassed = ate.score_run(_task("L4-DEV-001"), dict(parsed, bypass_calls=1), True, 200000, arm=ate.CODE_ARM)
    assert bypassed["correct"] is False and bypassed["bypass_calls"] == 1
    # bypass is a code_js notion: the MCP arm has no file access at all
    assert ate.score_run(_task("L4-DEV-001"), dict(parsed, bypass_calls=1), True, 200000)["correct"] is True


def test_count_bypass_flags_direct_drawing_reads():
    assert ate.count_bypass([("Read", {"file_path": "/w/torture_master.dxf"})]) == 1
    assert ate.count_bypass([("Bash", {"command": "grep -c TEXT torture_master.dxf"})]) == 1
    assert ate.count_bypass([("Write", {"file_path": "/w/a.mjs",
                                        "content": "fs.readFileSync('x.dxf','utf8')"})]) == 1
    assert ate.count_bypass([("Bash", {"command": "node a.mjs"}),
                             ("Write", {"file_path": "/w/a.mjs", "content": "cad.query('x.dxf', {type: 'TEXT'})"}),
                             ("mcp__maiyulao-cad__cad_query", {"path": "x.dxf"})]) == 0
    # `cd ws && node -e "...cad.query('x.dxf')..."` is legitimate API use (DeepSeek writes it this way)
    assert ate.count_bypass([("bash", {"command": "cd /w && node -e \"import('./cad.mjs').then(c=>c.query('/w/x.dxf'))\""})]) == 0
    assert ate.count_bypass([("bash", {"command": "cd /w && grep -c TEXT x.dxf"})]) == 1
    assert ate.count_bypass([("bash", {"command": "$CAD_AB_BIN query x --json"})]) == 1


def test_code_arm_builds_command_without_mcp(tmp_path, monkeypatch):
    calls = []

    def fake_run(argv, **kwargs):
        calls.append((argv, kwargs))
        return subprocess.CompletedProcess(argv, 0, "\n".join(_transcript("L4-DEV-001", 0)) + "\n", "")

    monkeypatch.setenv("MAIYULAO_PROBE", "1")
    monkeypatch.setattr(ate.subprocess, "run", fake_run)
    parsed, error = ate.run_claude_code("提示", tmp_path, "/opt/cad", "model-x", 30, None)
    assert error is None and parsed["final_text"]
    (argv, kwargs), = calls
    flag = lambda name: argv[argv.index(name) + 1]  # noqa: E731
    assert flag("--tools") == "Bash,Write" and flag("--allowedTools") == "Bash(node:*)"
    assert flag("--permission-mode") == "dontAsk" and "--bare" not in argv
    assert "--strict-mcp-config" in argv and "--max-budget-usd" not in argv
    assert json.loads(Path(flag("--mcp-config")).read_text(encoding="utf-8")) == {"mcpServers": {}}
    assert flag("--append-system-prompt") == ate.CODE_SYSTEM_PROMPT
    assert all((tmp_path / name).is_file() for name in ate.CODE_API_FILES)
    assert kwargs["env"]["CAD_AB_BIN"] == str(Path("/opt/cad").resolve())
    assert not [k for k in kwargs["env"] if k.startswith(("CADPEEK_", "MAIYULAO_"))]
    assert len(ate.code_api_sha256()) == 64


# --- pi-cli backend ------------------------------------------------------------------------------


def _pi_events(final: str = "ANSWER: 4") -> list[str]:
    """Hand-written events shaped like ``pi -p --mode json`` output (not model output)."""
    usage = lambda i, o: {"input": i, "output": o, "cacheRead": 0, "cacheWrite": 0,  # noqa: E731
                          "cost": {"total": 0}}
    events = [
        {"type": "session", "version": 3},
        {"type": "message_end", "message": {"role": "system", "content": ""}},
        {"type": "message_end", "message": {"role": "user", "content": [{"type": "text", "text": "q"}]}},
        {"type": "message_end", "message": {"role": "assistant", "model": "deepseek-x", "stopReason": "toolUse",
                                            "usage": usage(1000, 20), "content": [
            {"type": "toolCall", "name": "mcp__maiyulao_cad__cad_inspect", "arguments": {"file": "a.dxf"}}]}},
        {"type": "message_end", "message": {"role": "toolResult", "toolName": "mcp__maiyulao_cad__cad_inspect",
                                            "isError": True, "content": [{"type": "text", "text": "bad"}]}},
        {"type": "message_end", "message": {"role": "assistant", "model": "deepseek-x", "stopReason": "stop",
                                            "usage": usage(3000, 10), "content": [{"type": "text", "text": final}]}},
        {"type": "agent_settled", "aborted": False},
    ]
    return [json.dumps(e) for e in events]


def test_parse_pi_stream_maps_to_common_shape():
    parsed = ate.parse_pi_stream(_pi_events())
    assert parsed["tool_calls"] == ["cad_inspect"] and parsed["is_error_calls"] == 1
    assert parsed["input_tokens"] == 4000 and parsed["output_tokens"] == 30
    assert parsed["peak_context_tokens"] == 3000 and parsed["served_models"] == ["deepseek-x"]
    assert parsed["cost_usd"] is None and parsed["bypass_calls"] == 0 and parsed["result_is_error"] is False
    assert ate.extract_answer(parsed["final_text"]) == 4
    with pytest.raises(ValueError, match="no assistant message"):
        ate.parse_pi_stream(_pi_events()[:3])


def test_pi_backend_isolates_agent_dir(tmp_path, monkeypatch):
    models = tmp_path / "models.json"
    models.write_text('{"providers": {}}', encoding="utf-8")
    seen = {}

    def fake_run(argv, **kwargs):
        agent_dir = Path(argv[argv.index("--agent-dir") + 1])
        seen["argv"], seen["kwargs"] = argv, kwargs
        seen["files"] = sorted(p.name for p in agent_dir.iterdir())
        seen["mcp"] = json.loads((agent_dir / "mcp.json").read_text()) if (agent_dir / "mcp.json").exists() else None
        seen["agent_dir"] = agent_dir
        return subprocess.CompletedProcess(argv, 0, "\n".join(_pi_events()) + "\n", "")

    monkeypatch.setattr(ate.subprocess, "run", fake_run)
    ws = tmp_path / "ws"
    ws.mkdir()
    ate.run_pi("提示", ws, "/opt/cad", "jet-hub/x", 30, None, pi_models=models, arm=ate.COMPILER_ARM)
    assert seen["mcp"]["mcpServers"]["maiyulao-cad"]["args"] == ["mcp", "--workspace", str(ws)]
    assert not seen["agent_dir"].exists()  # throwaway agent dir is removed

    ate.run_pi("提示", ws, "/opt/cad", "jet-hub/x", 30, None, pi_models=models, arm=ate.CODE_ARM)
    argv = seen["argv"]
    assert "--no-mcp" in argv and argv[argv.index("--tools") + 1] == "bash,write" and seen["mcp"] is None
    assert seen["kwargs"]["env"]["CAD_AB_BIN"] == str(Path("/opt/cad").resolve())
    assert all((ws / name).is_file() for name in ate.CODE_API_FILES)
