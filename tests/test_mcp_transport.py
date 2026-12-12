"""A03. Exercise real stdin and stdout while the client keeps stdin open."""

import json
import os
import subprocess
import sys
import time
from pathlib import Path

import pytest


ROOT = Path(__file__).resolve().parents[1]
DRAWINGS = ROOT / "tests" / "fixtures" / "public_dwgs"


@pytest.fixture
def server(request):
    target = ROOT / "rust" / "cadpeek_rs" / "target"
    binary = os.environ.get("MAIYULAO_CAD_BIN")
    if not binary:
        binary = next(
            (path for path in (target / "debug" / "maiyulao-cad",
                               target / "release" / "maiyulao-cad") if path.is_file()),
            None,
        )
    assert binary, "Build the CLI or set MAIYULAO_CAD_BIN"
    proc = subprocess.Popen(
        [binary, "mcp"],
        env={**os.environ, "CADPEEK_MCP_WORKERS": "1", **getattr(request, "param", {})},
        stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
    )
    try:
        yield proc
    finally:
        if proc.poll() is None:
            proc.kill()
        proc.wait(timeout=5)
        proc.stdin.close()
        proc.stdout.close()
        proc.stderr.close()


def _call(i, heavy=False):
    filename = "canteen.dwg" if heavy else "sample_AC1018.dwg"
    args = {"file": str(DRAWINGS / filename)}
    args.update({"fields": "bbox"} if heavy else {"limit": 1})
    return {"jsonrpc": "2.0", "id": i, "method": "tools/call",
            "params": {"name": "cad_inspect" if heavy else "cad_query", "arguments": args}}


def _cancel(i):
    return {"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": i}}


def _encode(messages):
    return b"".join(json.dumps(m).encode() + b"\n" for m in messages)


def test_queued_cancellation_and_eof_drain(server):
    requests = [_call(1, heavy=True), _call(2), _cancel(2), _cancel(1), _call(2)]
    data, err = server.communicate(_encode(requests), timeout=15)
    assert server.returncode == 0, err
    responses = [json.loads(line) for line in data.splitlines()]
    assert [r["id"] for r in responses] == [2]
    assert responses[0]["result"]["isError"] is False


@pytest.mark.parametrize("server", [
    {"CADPEEK_MCP_INPUT_MB": "1", "CADPEEK_MCP_OUTPUT_MB": "1"},
], indirect=True)
def test_input_and_output_overflow_leave_control_and_next_tool_usable(server):
    dense = _call(1)
    dense["params"]["arguments"]["sample"] = [0] * 50_000
    assert len(_encode([dense])) < 1 << 20
    large = _call(2, heavy=True)
    args = large["params"]["arguments"]
    del args["fields"]
    args.update(full=True, include_entities=True)
    data, err = server.communicate(
        _encode([dense, large, _call(3), {"jsonrpc": "2.0", "method": "ping", "id": 4}]),
        timeout=20,
    )
    assert server.returncode == 0, err
    frames = [json.loads(line) for line in data.splitlines()]
    assert sorted(frame["id"] for frame in frames) == [1, 2, 3, 4]
    results = {r["id"]: r for r in frames}
    for i, code, executed in [(1, -32003, False), (2, -32002, True)]:
        assert results[i]["error"]["code"] == code
        assert results[i]["error"]["data"] == {"retryable": False, "executed": executed}
    assert results[3]["result"]["isError"] is False
    assert results[4]["result"] == {}


@pytest.mark.skipif(sys.platform != "linux", reason="Linux pipe sizing and select")
def test_saturation_ping_and_recovery(server):
    import select

    # Let one worker start a cold drawing while we enqueue 65 more jobs.
    server.stdin.write(_encode([_call(1, heavy=True)]))
    server.stdin.flush()
    time.sleep(0.05)
    start = time.monotonic()
    requests = [_call(i) for i in range(2, 67)]
    requests.append({"jsonrpc": "2.0", "id": -1, "method": "ping"})
    server.stdin.write(_encode(requests))
    server.stdin.flush()
    data = b""
    while data.count(b"\n") < 2:
        assert select.select([server.stdout], [], [], 2)[0], "control frames blocked"
        chunk = os.read(server.stdout.fileno(), 8192)
        assert chunk
        data += chunk
    assert time.monotonic() - start < 2
    print("saturation control latency", time.monotonic() - start)
    responses = [json.loads(line) for line in data.splitlines()[:2]]
    busy, pong = responses
    assert busy["id"] == 66 and busy["error"]["code"] == -32001
    assert busy["error"]["data"]["retryable"] is True
    assert pong == {"jsonrpc": "2.0", "id": -1, "result": {}}
    remainder, err = server.communicate(
        _encode([*(_cancel(i) for i in range(1, 66)), _call(66)]), timeout=15
    )
    assert server.returncode == 0, err
    assert len(remainder.splitlines()) == 1
    assert json.loads(remainder)["id"] == 66
    assert json.loads(remainder)["result"]["isError"] is False


@pytest.mark.skipif(os.name != "posix", reason="POSIX interruptible pipes")
def test_broken_output_interrupts_read(server):
    server.stdout.close()
    server.stdin.write(_encode([{"jsonrpc": "2.0", "method": "ping", "id": 1}]))
    server.stdin.flush()
    assert server.wait(timeout=5) != 0
    assert b"MCP stdout" in server.stderr.read()


@pytest.mark.skipif(sys.platform != "linux", reason="Requires Linux F_SETPIPE_SZ")
def test_stalled_output_interrupts_read(server):
    import fcntl

    fcntl.fcntl(server.stdout, fcntl.F_SETPIPE_SZ, 4096)
    start = time.monotonic()
    server.stdin.write(_encode([{"jsonrpc": "2.0", "method": "tools/list", "id": 1}]))
    server.stdin.flush()
    assert server.wait(timeout=6) != 0
    print("stalled output shutdown", time.monotonic() - start)
    assert b"frame write timed out" in server.stderr.read()
