"""Issue #1370 A. Replay live Web requests and named Python calls without leaking request data."""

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


def check_replay(trace, transport):
    rows = [json.loads(line) for line in trace.read_text(encoding="utf-8").splitlines()]
    assert rows and all(row.get("trace_id") for row in rows)
    starts = [row for row in rows if row["node"] == "trace.begin"]
    assert all(row["data"]["transport"] == transport for row in starts)
    ids = {row["trace_id"] for row in starts}
    assert len(ids) == len(starts)
    assert {row["trace_id"] for row in rows} == ids
    ends = [row for row in rows if row["node"] == "trace.end"]
    assert len(ends) == len(ids)
    assert {row["trace_id"] for row in ends} == ids
    replay = json.loads(subprocess.check_output(
        [CLI, "doctor", "--replay", str(trace), "--json"], timeout=30
    ))
    assert replay["complete"] and replay["incomplete_traces"] == 0
    assert replay["traces"] == len(starts)
    return [row["data"]["verb"] for row in starts], [row["data"]["ok"] for row in ends]


@pytest.mark.skipif(not CLI, reason="CLI required")
def test_live_web_requests_have_independent_scopes(tmp_path):
    trace = tmp_path / "web.jsonl"
    env = dict(os.environ, MAIYULAO_WEB_WORK_DIR=str(tmp_path), MAIYULAO_TRACE_JSONL=str(trace))
    server = subprocess.Popen(
        [CLI, "web", str(DRAWING), "--json", "--no-open", "--host", "127.0.0.1", "--port", "0"],
        env=env, cwd=tmp_path, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
    )
    watchdog = threading.Timer(60, server.kill)
    watchdog.start()
    try:
        banner = json.loads(server.stdout.readline())

        def get(route, status=200, authorized=True):
            conn = http.client.HTTPConnection("127.0.0.1", banner["port"], timeout=30)
            try:
                headers = {"Sec-Fetch-Site": "same-origin"}
                if authorized:
                    headers["Authorization"] = "Bearer " + banner["token"]
                conn.request("GET", route, headers=headers)
                res = conn.getresponse()
                assert res.status == status
                return json.loads(res.read())
            finally:
                conn.close()

        get("/api/session", 403, authorized=False)
        doc = get("/api/session")
        prefix = f"/api/docs/{doc['id']}/"
        get(prefix + "inspect")
        get(prefix + "inspect?detail=info")
        get(prefix + "measure")
        get(prefix + "rooms")
        get(prefix + "private-route?input=private-input", 404)
        # Replay while the server is alive. No server-lifetime CLI trace may remain open.
        verbs, success = check_replay(trace, "web")
        assert verbs == ["startup", "session", "inspect", "inspect", "measure", "rooms", "unknown"]
        assert success == [True] * 6 + [False]
        text = trace.read_text(encoding="utf-8")
        assert not any(secret in text for secret in (banner["token"], "private-route", "private-input"))
    finally:
        watchdog.cancel()
        server.terminate()
        try:
            server.wait(timeout=10)
        except subprocess.TimeoutExpired:
            server.kill()
            server.wait(timeout=10)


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
