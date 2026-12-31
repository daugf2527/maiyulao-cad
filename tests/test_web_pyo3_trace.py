"""Issue #1370 A. Replay live Web requests and named Python calls without leaking request data."""

from collections import Counter
from concurrent.futures import ThreadPoolExecutor
import contextlib
import http.client
import json
import os
from pathlib import Path
import subprocess
import sys
import threading

import pytest


ROOT = Path(__file__).resolve().parents[1]
DRAWING = ROOT / "tests/fixtures/synthetic_refactor/tiny.dxf"
CLI = os.environ.get("MAIYULAO_CAD_BIN") or os.environ.get("CAD_BIN")


def read_rows(trace):
    return [json.loads(line) for line in trace.read_text(encoding="utf-8").splitlines()]


def check_replay(trace, transport, process_nodes=()):
    """`process_nodes` are records a process makes before any request scope opens."""
    rows = [row for row in read_rows(trace) if row["node"] not in process_nodes]
    assert rows and all(row.get("trace_id") for row in rows)
    starts = [row for row in rows if row["node"] == "trace.begin"]
    assert all(row["data"]["transport"] == transport for row in starts)
    ids = {row["trace_id"] for row in starts}
    assert len(ids) == len(starts)
    assert {row["trace_id"] for row in rows} == ids
    ends = [row for row in rows if row["node"] == "trace.end"]
    assert len(ends) == len(ids)
    assert {row["trace_id"] for row in ends} == ids
    # Each scope is self-contained even when scopes interleave in the journal.
    for trace_id in ids:
        own = [row for row in rows if row["trace_id"] == trace_id]
        assert own[0]["node"] == "trace.begin" and own[-1]["node"] == "trace.end"
        seqs = [row["seq"] for row in own]
        assert seqs == sorted(set(seqs)) and seqs[0] == 1
    replay = json.loads(subprocess.check_output(
        [CLI, "doctor", "--replay", str(trace), "--json"], timeout=30
    ))
    assert replay["complete"] and replay["incomplete_traces"] == 0
    assert replay["traces"] == len(starts)
    return [row["data"]["verb"] for row in starts], [row["data"]["ok"] for row in ends]


def end_by_verb(trace):
    rows = read_rows(trace)
    verbs = {row["trace_id"]: row["data"]["verb"] for row in rows if row["node"] == "trace.begin"}
    return [(verbs[row["trace_id"]], row["data"]) for row in rows if row["node"] == "trace.end"]


def outcomes(trace):
    return [(verb, data["ok"], data["error_code"]) for verb, data in end_by_verb(trace)]


def web_args(port=0, host="127.0.0.1"):
    return [CLI, "web", str(DRAWING), "--json", "--no-open", "--host", host, "--port", str(port)]


def web_env(tmp_path, trace):
    return dict(os.environ, MAIYULAO_WEB_WORK_DIR=str(tmp_path), MAIYULAO_TRACE_JSONL=str(trace))


@contextlib.contextmanager
def web_server(tmp_path, trace):
    server = subprocess.Popen(
        web_args(), env=web_env(tmp_path, trace), cwd=tmp_path,
        stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
    )
    watchdog = threading.Timer(90, server.kill)
    watchdog.start()
    try:
        banner = json.loads(server.stdout.readline())

        def get(route, status=200, authorized=True, method="GET"):
            conn = http.client.HTTPConnection("127.0.0.1", banner["port"], timeout=30)
            try:
                headers = {"Sec-Fetch-Site": "same-origin"}
                if authorized:
                    headers["Authorization"] = "Bearer " + banner["token"]
                conn.request(method, route, headers=headers)
                res = conn.getresponse()
                assert res.status == status
                return json.loads(res.read())
            finally:
                conn.close()

        yield banner, get
    finally:
        watchdog.cancel()
        server.terminate()
        try:
            server.wait(timeout=10)
        except subprocess.TimeoutExpired:
            server.kill()
            server.wait(timeout=10)


@pytest.mark.skipif(not CLI, reason="CLI required")
def test_live_web_requests_have_independent_scopes(tmp_path):
    trace = tmp_path / "web.jsonl"
    with web_server(tmp_path, trace) as (banner, get):
        get("/api/session", 403, authorized=False)
        doc = get("/api/session")
        prefix = f"/api/docs/{doc['id']}/"
        get(prefix + "inspect")
        get(prefix + "inspect?detail=info")
        get(prefix + "measure")
        get(prefix + "rooms")
        get(prefix + "private-route?input=private-input", 404)
        get(prefix + "ask", 503, method="POST")
        # Replay while the server is alive. No server-lifetime CLI trace may remain open.
        verbs, _ = check_replay(trace, "web")
        assert verbs == ["startup", "session", "inspect", "inspect", "measure", "rooms", "unknown", "ask"]
        # OpenTelemetry server spans: a 4xx stays ok with the body's code, a 5xx fails with it.
        assert outcomes(trace) == [
            ("startup", True, None), ("session", True, None), ("inspect", True, None),
            ("inspect", True, None), ("measure", True, None), ("rooms", True, None),
            ("unknown", True, "NOT_FOUND"), ("ask", False, "ASSISTANT_UNAVAILABLE"),
        ]
        text = trace.read_text(encoding="utf-8")
        assert not any(secret in text for secret in (banner["token"], "private-route", "private-input"))


@pytest.mark.skipif(not CLI, reason="CLI required")
def test_concurrent_web_requests_replay_independently(tmp_path):
    trace = tmp_path / "web-concurrent.jsonl"
    with web_server(tmp_path, trace) as (banner, get):
        doc = get("/api/session")
        prefix = f"/api/docs/{doc['id']}/"
        plan = [("inspect", 200), ("measure", 200), ("ask", 503), ("rooms", 200),
                ("private-route", 404)] * 6
        start = threading.Barrier(8, timeout=30)

        def hit(index):
            route, status = plan[index]
            if index < 8:
                start.wait()  # release the first wave together so request scopes overlap
            get(prefix + route, status, method="POST" if route == "ask" else "GET")
            return route

        with ThreadPoolExecutor(max_workers=8) as pool:
            done = list(pool.map(hit, range(len(plan))))
        assert len(done) == len(plan)
        verbs, success = check_replay(trace, "web")
        assert verbs[:2] == ["startup", "session"]
        assert Counter(verbs[2:]) == Counter(
            "unknown" if route == "private-route" else route for route, _ in plan
        )
        # Every request closes with its own status: concurrent failures never leak into successes.
        assert Counter(outcomes(trace)) == Counter(
            {("startup", True, None): 1, ("session", True, None): 1, ("inspect", True, None): 6,
             ("measure", True, None): 6, ("rooms", True, None): 6,
             ("unknown", True, "NOT_FOUND"): 6, ("ask", False, "ASSISTANT_UNAVAILABLE"): 6}
        )
        assert sum(success) == len(success) - 6


def failed_startup(tmp_path, trace, args):
    run = subprocess.run(args, env=web_env(tmp_path, trace), cwd=tmp_path, stdin=subprocess.DEVNULL,
                         capture_output=True, text=True, timeout=60)
    assert run.returncode != 0, run.stdout
    verbs, _ = check_replay(trace, "web")
    assert verbs == ["startup"]
    return outcomes(trace)


@pytest.mark.skipif(not CLI, reason="CLI required")
def test_web_startup_failure_closes_startup_span_as_failed(tmp_path):
    bad_host = failed_startup(tmp_path, tmp_path / "bad-host.jsonl", web_args(host="not-a-host"))
    assert bad_host == [("startup", False, "INVALID_ARGS")]
    trace = tmp_path / "taken.jsonl"
    with web_server(tmp_path, tmp_path / "owner.jsonl") as (banner, _):
        taken = failed_startup(tmp_path, trace, web_args(port=banner["port"]))
    assert taken == [("startup", False, "RUNTIME_ERROR")]


@pytest.mark.skipif(not CLI, reason="CLI required")
def test_mcp_eval_trace_uses_the_script_error_code(tmp_path):
    trace = tmp_path / "mcp.jsonl"
    calls = ["return (", 'throw new Error("boom");', "return 1;"]
    requests = b"".join(
        json.dumps({"jsonrpc": "2.0", "id": i, "method": "tools/call",
                    "params": {"name": "cad_eval", "arguments": {"code": code}}}).encode() + b"\n"
        for i, code in enumerate(calls, 1)
    )
    env = dict(os.environ, CADPEEK_MCP_WORKERS="1", MAIYULAO_TRACE_JSONL=str(trace))
    run = subprocess.run([CLI, "mcp"], input=requests, env=env, cwd=tmp_path,
                         capture_output=True, timeout=60)
    replies = {reply["id"]: reply for reply in map(json.loads, run.stdout.splitlines())}
    assert [replies[i]["result"].get("isError", False) for i in (1, 2, 3)] == [True, True, False]
    verbs, _ = check_replay(trace, "mcp", process_nodes={"runtime.rayon"})
    assert verbs == ["eval"] * 3
    # Same codes the CLI and PyO3 record, not the MCP reply's generic runtime error.
    assert sorted(outcomes(trace), key=str) == sorted(
        [("eval", False, "SYNTAX_ERROR"), ("eval", False, "RUNTIME_ERROR"), ("eval", True, None)],
        key=str,
    )


@pytest.mark.skipif(not CLI, reason="CLI required")
def test_python_calls_use_operation_names(tmp_path):
    pytest.importorskip("cadpeek")
    trace = tmp_path / "python.jsonl"
    subprocess.run(
        [sys.executable, "-c", "import cadpeek,sys; p=sys.argv[1]; cadpeek.probe(p); "
         "cadpeek.inspect(p); cadpeek.measure(p); cadpeek.render(p, sys.argv[2])", str(DRAWING), str(tmp_path / "tiny.svg")],
        env=dict(os.environ, MAIYULAO_TRACE_JSONL=str(trace)), check=True, timeout=60,
    )
    verbs, success = check_replay(trace, "pyo3")
    assert verbs == ["probe", "inspect", "measure", "export_svg"]
    assert all(success)


@pytest.mark.skipif(not CLI, reason="CLI required")
def test_failed_python_eval_closes_trace_as_failed(tmp_path):
    pytest.importorskip("cadpeek")
    trace = tmp_path / "eval.jsonl"
    code = r"""
import cadpeek, json
results = [cadpeek.cad_eval(src) for src in ("return (", 'throw new Error("boom");', "return 1;")]
print(json.dumps([[r["ok"], r.get("error_code")] for r in results]))
"""
    out = subprocess.run(
        [sys.executable, "-c", code], env=dict(os.environ, MAIYULAO_TRACE_JSONL=str(trace)),
        check=True, capture_output=True, text=True, timeout=60,
    )
    # The Python contract is unchanged: a failed script is returned as data, not raised.
    assert json.loads(out.stdout) == [[False, "SYNTAX_ERROR"], [False, "RUNTIME_ERROR"], [True, None]]
    verbs, success = check_replay(trace, "pyo3")
    assert verbs == ["eval", "eval", "eval"]
    assert success == [False, False, True]
    assert [data["error_code"] for _, data in end_by_verb(trace)] == ["SYNTAX_ERROR", "RUNTIME_ERROR", None]


@pytest.mark.skipif(not CLI, reason="CLI required")
@pytest.mark.skipif(not hasattr(os, "fork"), reason="fork required")
def test_forked_child_refusal_closes_trace_as_failed(tmp_path):
    pytest.importorskip("cadpeek")
    trace = tmp_path / "fork.jsonl"
    code = r"""
import cadpeek, os, sys, warnings
warnings.simplefilter("ignore", DeprecationWarning)  # fork with live worker threads is the case
p, svg = sys.argv[1], sys.argv[2]
cadpeek.probe(p)  # the parent now owns the CAD worker threads
pid = os.fork()
if pid == 0:
    status = 0
    for call in (lambda: cadpeek.probe(p), lambda: cadpeek.render(p, svg)):
        try:
            call()
        except RuntimeError as exc:
            status |= 0 if "cannot survive fork" in str(exc) else 2
        else:
            status |= 4
    os._exit(status)
_, raw = os.waitpid(pid, 0)
sys.exit(os.waitstatus_to_exitcode(raw))
"""
    subprocess.run(
        [sys.executable, "-c", code, str(DRAWING), str(tmp_path / "tiny.svg")],
        env=dict(os.environ, MAIYULAO_TRACE_JSONL=str(trace)), check=True, timeout=60,
    )
    # The parent's call succeeds; both refused child calls still leave a closed, failed span.
    verbs, _ = check_replay(trace, "pyo3")
    assert sorted(verbs) == ["export_svg", "probe", "probe"]
    assert sorted(outcomes(trace), key=str) == sorted(
        [("probe", True, None), ("probe", False, "RUNTIME_ERROR"),
         ("export_svg", False, "RUNTIME_ERROR")],
        key=str,
    )
    assert not (tmp_path / "tiny.svg").exists()


@pytest.mark.skipif(not CLI, reason="CLI required")
def test_python_pool_init_failure_closes_trace_as_failed(tmp_path):
    pytest.importorskip("cadpeek")
    trace = tmp_path / "pool.jsonl"
    code = r"""
import cadpeek, sys
p, svg = sys.argv[1], sys.argv[2]
for call in (lambda: cadpeek.probe(p), lambda: cadpeek.render(p, svg)):
    try:
        call()
    except RuntimeError as exc:
        assert "Invalid CADPEEK_PYTHON_THREADS" in str(exc)
    else:
        raise AssertionError("invalid pool configuration was accepted")
"""
    subprocess.run(
        [sys.executable, "-c", code, str(DRAWING), str(tmp_path / "tiny.svg")],
        env=dict(os.environ, MAIYULAO_TRACE_JSONL=str(trace), CADPEEK_PYTHON_THREADS="0"),
        check=True, timeout=60,
    )
    verbs, success = check_replay(trace, "pyo3")
    assert verbs == ["probe", "export_svg"]
    assert success == [False, False]
    assert [data["error_code"] for _, data in end_by_verb(trace)] == ["RUNTIME_ERROR", "RUNTIME_ERROR"]
    assert not (tmp_path / "tiny.svg").exists()
