"""Wave 5 Stream 2 MCP stdio transport, security sandboxes, and schema contract tests.

Covers GitHub Issues:
  - #23: Malformed first line (UTF-8 BOM / null / garbage / bad Content-Length) must never wedge session
  - #24: cad_render / cad_crop labels_json refuses overwriting existing files unless overwrite=True
  - #25: MCP output paths (out, labels_json, csv_dir, etc.) enforce canonicalized directory sandbox
  - #31: --allow-external-xrefs server flag acts as a hard security ceiling (inherit true, narrow false, reject widening)
  - #33: Oversize MCP frame (>32 MiB) emits JSON-RPC error and exits non-zero; uniform null/type/enum validation & schema contract
"""

from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path

import ezdxf
import pytest

ROOT = Path(__file__).resolve().parents[1]


def _cli_bin() -> str:
    for env_key in ("MAIYULAO_CAD_BIN", "CADPEEK_CLI_BIN", "CAD_BIN"):
        val = os.environ.get(env_key, "").strip()
        if val and Path(val).is_file():
            return val
    target = ROOT / "rust" / "cadpeek_rs" / "target"
    for profile in ("debug", "release"):
        cand = target / profile / "maiyulao-cad"
        if cand.is_file():
            return str(cand)
    raise AssertionError("maiyulao-cad binary not found; build CLI or set MAIYULAO_CAD_BIN")


def _hermetic_env() -> dict[str, str]:
    env = {
        k: v
        for k, v in os.environ.items()
        if not k.startswith("CADPEEK_") and not k.startswith("MAIYULAO_")
    }
    env["CADPEEK_MCP_WORKERS"] = "1"
    return env


def _make_simple_dxf(path: Path) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    doc = ezdxf.new("R2010", units=4)
    msp = doc.modelspace()
    msp.add_lwpolyline([(0, 0), (100, 0), (100, 60), (0, 60)], close=True)
    msp.add_text("ROOM_A", dxfattribs={"height": 5, "insert": (20, 25)})
    doc.saveas(path)
    return path


def _run_mcp_batch(
    raw_stdin: bytes,
    *,
    extra_cli_args: list[str] | None = None,
    global_cli_args: list[str] | None = None,
    cwd: Path | None = None,
    timeout: float = 30.0,
) -> subprocess.CompletedProcess[bytes]:
    argv = [_cli_bin()]
    if global_cli_args:
        argv.extend(global_cli_args)
    argv.append("mcp")
    if extra_cli_args:
        argv.extend(extra_cli_args)
    return subprocess.run(
        argv,
        input=raw_stdin,
        capture_output=True,
        cwd=str(cwd) if cwd else None,
        env=_hermetic_env(),
        timeout=timeout,
    )


def _call_msg(req_id: int, name: str, arguments: dict) -> dict:
    return {
        "jsonrpc": "2.0",
        "id": req_id,
        "method": "tools/call",
        "params": {"name": name, "arguments": arguments},
    }


# ---------------------------------------------------------------------------
# Issue #23: Malformed first line (BOM / null / garbage / bad Content-Length)
# ---------------------------------------------------------------------------


def test_issue23_utf8_bom_first_line_and_content_length(tmp_path: Path) -> None:
    payload = (
        b'\xef\xbb\xbf{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}\n'
        b'{"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}\n'
    )
    cp = _run_mcp_batch(payload, cwd=tmp_path)
    assert cp.returncode == 0, cp.stderr.decode("utf-8", "replace")
    lines = [json.loads(line) for line in cp.stdout.splitlines() if line.strip()]
    assert [r["id"] for r in lines] == [1, 2]
    assert lines[0]["result"]["serverInfo"]["name"] == "maiyulao-cad"
    assert [t["name"] for t in lines[1]["result"]["tools"]] == ["cad_eval"]

    body = b'{"jsonrpc":"2.0","id":10,"method":"ping"}'
    cl_bom = b"\xef\xbb\xbf" + f"Content-Length: {len(body)}\r\n\r\n".encode("ascii") + body
    cp_cl = _run_mcp_batch(cl_bom, cwd=tmp_path)
    assert cp_cl.returncode == 0
    assert cp_cl.stdout.startswith(b"Content-Length: ")
    _, raw_json = cp_cl.stdout.split(b"\r\n\r\n", 1)
    assert json.loads(raw_json) == {"jsonrpc": "2.0", "id": 10, "result": {}}


@pytest.mark.parametrize(
    "bad_first_line,expected_code",
    [
        (b"null\n", -32600),
        (b"123\n", -32600),
        (b"garbage_not_json\n", -32700),
        (b"Content-Length: invalid_int\r\n\r\n", -32700),
    ],
)
def test_issue23_null_and_garbage_first_line_do_not_wedge_subsequent_requests(
    tmp_path: Path, bad_first_line: bytes, expected_code: int
) -> None:
    follow_up = (
        b'{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}\n'
        b'{"jsonrpc":"2.0","id":2,"method":"ping"}\n'
    )
    cp = _run_mcp_batch(bad_first_line + follow_up, cwd=tmp_path)
    assert cp.returncode == 0, cp.stderr.decode("utf-8", "replace")
    out_text = cp.stdout.decode("utf-8")
    assert str(expected_code) in out_text, out_text
    decoder = json.JSONDecoder()
    json_items = []
    idx = 0
    while idx < len(out_text):
        brace = out_text.find("{", idx)
        if brace == -1:
            break
        obj, end = decoder.raw_decode(out_text, brace)
        json_items.append(obj)
        idx = end
    by_id = {item.get("id"): item for item in json_items}
    assert None in by_id
    assert by_id[None]["error"]["code"] == expected_code
    assert by_id[1]["result"]["serverInfo"]["name"] == "maiyulao-cad"
    assert by_id[2]["result"] == {}


# ---------------------------------------------------------------------------
# Issue #24: cad_render labels_json overwrite guard (`overwrite: true` required)
# ---------------------------------------------------------------------------


def test_issue33_oversize_40mib_message_emits_error_and_exits_nonzero(
    tmp_path: Path,
) -> None:
    # 1. Oversize Content-Length (40 MiB > 32 MiB MAX_MCP_MESSAGE_BYTES)
    forty_mib = 40 * 1024 * 1024
    cp_cl = _run_mcp_batch(
        f"Content-Length: {forty_mib}\r\n\r\n".encode("ascii"), cwd=tmp_path
    )
    assert cp_cl.returncode != 0
    assert cp_cl.stdout.startswith(b"Content-Length: ")
    _, cl_body = cp_cl.stdout.split(b"\r\n\r\n", 1)
    cl_err = json.loads(cl_body)
    assert cl_err["error"]["code"] == -32600

    # 2. Oversize single newline message (40 MiB payload streamed over real pipe)
    proc = subprocess.Popen(
        [_cli_bin(), "mcp"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        cwd=str(tmp_path),
        env=_hermetic_env(),
    )
    assert proc.stdin is not None and proc.stdout is not None and proc.stderr is not None
    chunk = b"x" * (1024 * 1024)
    try:
        proc.stdin.write(b'{"jsonrpc":"2.0","id":1,"method":"ping","pad":"')
        for _ in range(40):
            proc.stdin.write(chunk)
        proc.stdin.write(b'"}\n')
        proc.stdin.close()
    except BrokenPipeError:
        pass
    out_bytes = proc.stdout.read()
    err_bytes = proc.stderr.read()
    rc = proc.wait(timeout=15)
    proc.stdout.close()
    proc.stderr.close()

    assert rc != 0, f"expected non-zero exit on 40 MiB frame, got rc={rc}, stderr={err_bytes!r}"
    resp = json.loads(out_bytes.decode("utf-8").strip().splitlines()[0])
    assert resp["error"]["code"] == -32600




def test_retired_schema_and_legacy_mcp_profiles(tmp_path: Path) -> None:
    """Retired schema verb, legacy --profile flag, and legacy tool names fail closed."""
    assert subprocess.run([_cli_bin(), "schema"], capture_output=True, env=_hermetic_env()).returncode != 0
    assert subprocess.run([_cli_bin(), "mcp", "--profile", "core"], capture_output=True, env=_hermetic_env()).returncode != 0
    payload = b"".join(
        json.dumps(m).encode("utf-8") + b"\n"
        for m in [
            {"jsonrpc": "2.0", "id": 1, "method": "tools/list"},
            _call_msg(2, "cad_inspect", {"file": "missing.dwg"}),
        ]
    )
    cp = _run_mcp_batch(payload, cwd=tmp_path)
    lines = [json.loads(line) for line in cp.stdout.decode("utf-8").splitlines() if line.strip()]
    assert [t["name"] for t in lines[0]["result"]["tools"]] == ["cad_eval"]
    assert lines[1]["error"]["code"] == -32602
