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


def test_issue24_cad_render_labels_json_refuses_overwrite_without_flag(tmp_path: Path) -> None:
    dxf = _make_simple_dxf(tmp_path / "plan.dxf")
    victim = tmp_path / "victim.json"
    original_bytes = b'{"important":"user data"}\n'
    victim.write_bytes(original_bytes)
    out_img = tmp_path / "out.jpg"

    # 1. Default (overwrite omitted) refuses to overwrite victim.json
    req1 = json.dumps(
        _call_msg(
            1,
            "cad_render",
            {"file": str(dxf), "out": str(out_img), "labels_json": str(victim)},
        )
    ).encode("utf-8") + b"\n"
    cp1 = _run_mcp_batch(req1, cwd=tmp_path)
    assert cp1.returncode == 0
    res1 = json.loads(cp1.stdout)["result"]
    assert res1["isError"] is True
    inner1 = json.loads(res1["content"][0]["text"])
    assert inner1["ok"] is False
    assert inner1["error_code"] == "INVALID_ARGS"
    assert "FileExists" in inner1["error"] or "already exists" in inner1["error"]
    assert victim.read_bytes() == original_bytes

    # 2. Explicit overwrite=False also refuses
    req2 = json.dumps(
        _call_msg(
            2,
            "cad_render",
            {
                "file": str(dxf),
                "out": str(out_img),
                "labels_json": str(victim),
                "overwrite": False,
            },
        )
    ).encode("utf-8") + b"\n"
    res2 = json.loads(_run_mcp_batch(req2, cwd=tmp_path).stdout)["result"]
    assert res2["isError"] is True
    assert victim.read_bytes() == original_bytes

    # 3. Explicit overwrite=True permits overwriting labels_json
    req3 = json.dumps(
        _call_msg(
            3,
            "cad_render",
            {
                "file": str(dxf),
                "out": str(out_img),
                "labels_json": str(victim),
                "overwrite": True,
            },
        )
    ).encode("utf-8") + b"\n"
    res3 = json.loads(_run_mcp_batch(req3, cwd=tmp_path).stdout)["result"]
    assert res3["isError"] is False, res3
    exported = json.loads(victim.read_text(encoding="utf-8"))
    assert "labels" in exported and exported["label_count"] >= 1

    # 4. Verify `overwrite` is declared in tools/list for cad_render (legacy core profile)
    tl_cp = _run_mcp_batch(
        b'{"jsonrpc":"2.0","id":4,"method":"tools/list"}\n',
        extra_cli_args=["--profile", "core"],
        cwd=tmp_path,
    )
    tools = {t["name"]: t for t in json.loads(tl_cp.stdout)["result"]["tools"]}
    ow_schema = tools["cad_render"]["inputSchema"]["properties"]["overwrite"]
    assert ow_schema["type"] == "boolean"
    assert ow_schema["default"] is False


# ---------------------------------------------------------------------------
# Issue #25: MCP output path directory sandbox (--workspace / --allow-external-output)
# ---------------------------------------------------------------------------


def test_issue25_output_path_sandbox_blocks_traversal_symlinks_and_outside_dirs(
    tmp_path: Path,
) -> None:
    server_cwd = tmp_path / "server_cwd"
    draw_dir = tmp_path / "drawings"
    outside_dir = tmp_path / "outside_untrusted"
    ws_dir = tmp_path / "explicit_workspace"
    for d in (server_cwd, draw_dir, outside_dir, ws_dir):
        d.mkdir(parents=True, exist_ok=True)
    (draw_dir / ".git").mkdir()

    dxf = _make_simple_dxf(draw_dir / "sheet.dxf")
    sym_dir = draw_dir / "escape_dir_link"
    sym_dir.symlink_to(outside_dir, target_is_directory=True)
    dangling_link = draw_dir / "dangling_out.jpg"
    dangling_link.symlink_to(outside_dir / "via_dangling.jpg")
    existing_subdir = draw_dir / "already_a_dir"
    existing_subdir.mkdir()

    blocked_calls = [
        ("cad_render", {"file": str(dxf), "out": str(outside_dir / "mcp_trav.jpg")}),
        ("cad_render", {"file": str(dxf), "out": str(draw_dir / ".." / "outside_untrusted" / "dotdot.jpg")}),
        ("cad_render", {"file": str(dxf), "out": str(sym_dir / "via_symlink.jpg")}),
        ("cad_render", {"file": str(dxf), "out": str(dangling_link)}),
        ("cad_render", {"file": str(dxf), "out": str(existing_subdir)}),
        (
            "cad_render",
            {
                "file": str(dxf),
                "out": str(draw_dir / "ok.jpg"),
                "labels_json": str(outside_dir / "outside_labels.json"),
            },
        ),
        (
            "cad_annotate",
            {
                "file": str(dxf),
                "out": str(outside_dir / "ann.dxf"),
                "notes": [{"x": 10.0, "y": 10.0, "message": "escape"}],
            },
        ),
        (
            "cad_diff",
            {
                "file_a": str(dxf),
                "file_b": str(dxf),
                "out": str(outside_dir / "diff.pdf"),
            },
        ),
        (
            "cad_measure",
            {
                "file": str(dxf),
                "csv_dir": str(outside_dir / "csv_escape"),
            },
        ),
    ]

    reqs = b"".join(
        json.dumps(_call_msg(idx, tool, args)).encode("utf-8") + b"\n"
        for idx, (tool, args) in enumerate(blocked_calls, start=1)
    )
    cp = _run_mcp_batch(reqs, cwd=server_cwd)
    assert cp.returncode == 0, cp.stderr.decode("utf-8", "replace")
    replies = [json.loads(line) for line in cp.stdout.splitlines() if line.strip()]
    assert len(replies) == len(blocked_calls)
    for rep in replies:
        assert rep["result"]["isError"] is True, rep
        err = json.loads(rep["result"]["content"][0]["text"])
        assert err["error_code"] == "INVALID_ARGS", err
    assert list(outside_dir.iterdir()) == []

    # Same-dir / subdir of drawing and server_cwd are permitted by default
    ok_reqs = b"".join(
        [
            json.dumps(
                _call_msg(
                    101,
                    "cad_render",
                    {"file": str(dxf), "out": str(draw_dir / "sub" / "render.jpg")},
                )
            ).encode("utf-8")
            + b"\n",
            json.dumps(
                _call_msg(
                    102,
                    "cad_render",
                    {"file": str(dxf), "out": str(server_cwd / "cwd_render.jpg")},
                )
            ).encode("utf-8")
            + b"\n",
        ]
    )
    cp_ok = _run_mcp_batch(ok_reqs, cwd=server_cwd)
    assert cp_ok.returncode == 0
    for line in cp_ok.stdout.splitlines():
        assert json.loads(line)["result"]["isError"] is False
    assert (draw_dir / "sub" / "render.jpg").is_file()
    assert (server_cwd / "cwd_render.jpg").is_file()

    # --workspace <ws_dir> allows writing inside ws_dir while still blocking outside_dir
    ws_reqs = b"".join(
        [
            json.dumps(
                _call_msg(
                    201,
                    "cad_render",
                    {"file": str(dxf), "out": str(ws_dir / "ws_ok.jpg")},
                )
            ).encode("utf-8")
            + b"\n",
            json.dumps(
                _call_msg(
                    202,
                    "cad_render",
                    {"file": str(dxf), "out": str(outside_dir / "still_blocked.jpg")},
                )
            ).encode("utf-8")
            + b"\n",
        ]
    )
    cp_ws = _run_mcp_batch(
        ws_reqs, extra_cli_args=["--workspace", str(ws_dir)], cwd=server_cwd
    )
    assert cp_ws.returncode == 0
    ws_res = {r["id"]: r["result"] for r in map(json.loads, cp_ws.stdout.splitlines())}
    assert ws_res[201]["isError"] is False
    assert (ws_dir / "ws_ok.jpg").is_file()
    assert ws_res[202]["isError"] is True
    assert not (outside_dir / "still_blocked.jpg").exists()

    # --allow-external-output explicitly permits writing to outside_dir
    ext_req = (
        json.dumps(
            _call_msg(
                301,
                "cad_render",
                {"file": str(dxf), "out": str(outside_dir / "opt_in_ok.jpg")},
            )
        ).encode("utf-8")
        + b"\n"
    )
    cp_ext = _run_mcp_batch(
        ext_req, extra_cli_args=["--allow-external-output"], cwd=server_cwd
    )
    assert cp_ext.returncode == 0
    assert json.loads(cp_ext.stdout)["result"]["isError"] is False
    assert (outside_dir / "opt_in_ok.jpg").is_file()


# ---------------------------------------------------------------------------
# Issue #31: allow_external_xrefs server hard ceiling vs per-call narrowing
# ---------------------------------------------------------------------------


def test_issue31_allow_external_xrefs_hard_ceiling_and_inheritance(tmp_path: Path) -> None:
    (tmp_path / ".git").mkdir()
    ext_dir = tmp_path / "external_lib"
    host_dir = tmp_path / "project_host"
    ext_dir.mkdir()
    host_dir.mkdir()

    xref_doc = ezdxf.new("R2010", units=4)
    xref_doc.modelspace().add_line((0, 0), (50, 0))
    xref_path = ext_dir / "shared_part.dxf"
    xref_doc.saveas(xref_path)

    host_doc = ezdxf.new("R2010", units=4)
    host_doc.add_xref_def(filename="../external_lib/shared_part.dxf", name="EXT_PART")
    host_doc.modelspace().add_blockref("EXT_PART", (0, 0))
    host_path = host_dir / "host.dxf"
    host_doc.saveas(host_path)

    # 1. Default server (no --allow-external-xrefs):
    #    - omitted -> sandbox blocks external XREF (0 expanded LINEs)
    #    - per-call allow_external_xrefs=True -> REJECTED (exceeds server ceiling)
    default_reqs = b"".join(
        [
            json.dumps(
                _call_msg(1, "cad_query", {"file": str(host_path), "types": "LINE"})
            ).encode("utf-8")
            + b"\n",
            json.dumps(
                _call_msg(
                    2,
                    "cad_query",
                    {
                        "file": str(host_path),
                        "types": "LINE",
                        "allow_external_xrefs": True,
                    },
                )
            ).encode("utf-8")
            + b"\n",
        ]
    )
    cp_def = _run_mcp_batch(default_reqs, cwd=tmp_path)
    assert cp_def.returncode == 0
    def_res = {r["id"]: r["result"] for r in map(json.loads, cp_def.stdout.splitlines())}
    assert def_res[1]["isError"] is False
    assert json.loads(def_res[1]["content"][0]["text"])["total"] == 0
    assert def_res[2]["isError"] is True
    err2 = json.loads(def_res[2]["content"][0]["text"])
    assert err2["error_code"] == "INVALID_ARGS"
    assert "PermissionDenied" in err2["error"] or "ceiling" in err2["error"]

    # 2. Server started with --allow-external-xrefs:
    #    - omitted (id=10) and null (id=11) inherit True -> external XREF line resolved (total == 1)!
    #    - per-call False (id=12) narrows to False -> external XREF blocked (total == 0)!
    #    - subsequent omitted call (id=13) still inherits True (total == 1)!
    allowed_reqs = b"".join(
        [
            json.dumps(
                _call_msg(10, "cad_query", {"file": str(host_path), "types": "LINE"})
            ).encode("utf-8")
            + b"\n",
            json.dumps(
                _call_msg(
                    11,
                    "cad_query",
                    {
                        "file": str(host_path),
                        "types": "LINE",
                        "allow_external_xrefs": None,
                    },
                )
            ).encode("utf-8")
            + b"\n",
            json.dumps(
                _call_msg(
                    12,
                    "cad_query",
                    {
                        "file": str(host_path),
                        "types": "LINE",
                        "allow_external_xrefs": False,
                    },
                )
            ).encode("utf-8")
            + b"\n",
            json.dumps(
                _call_msg(13, "cad_query", {"file": str(host_path), "types": "LINE"})
            ).encode("utf-8")
            + b"\n",
        ]
    )
    cp_allow = _run_mcp_batch(
        allowed_reqs, global_cli_args=["--allow-external-xrefs"], cwd=tmp_path
    )
    assert cp_allow.returncode == 0, cp_allow.stderr.decode("utf-8", "replace")
    allow_res = {
        r["id"]: json.loads(r["result"]["content"][0]["text"])
        for r in map(json.loads, cp_allow.stdout.splitlines())
    }
    assert allow_res[10]["total"] == 1
    assert allow_res[11]["total"] == 1
    assert allow_res[12]["total"] == 0
    assert allow_res[13]["total"] == 1


# ---------------------------------------------------------------------------
# Issue #33: Oversize message non-zero exit, null/type/enum parity & schema docs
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


def test_issue33_null_omission_strict_types_enums_and_schema_contract(
    tmp_path: Path,
) -> None:
    (tmp_path / ".git").mkdir()
    dxf = _make_simple_dxf(tmp_path / "types.dxf")

    # 1. Optional parameters set to null behave identically to omitted parameters
    null_calls = [
        (
            1,
            "cad_inspect",
            {"file": str(dxf), "max_texts": None, "budget_tokens": None, "full": None},
        ),
        (
            2,
            "cad_query",
            {
                "file": str(dxf),
                "source": None,
                "dependencies": None,
                "suggest_links": None,
                "group_by": None,
                "limit": None,
            },
        ),
        (
            3,
            "cad_measure",
            {
                "file": str(dxf),
                "only": None,
                "source": None,
                "unit": None,
                "scale": None,
                "gap_tol": None,
            },
        ),
    ]
    cp_null = _run_mcp_batch(
        b"".join(
            json.dumps(_call_msg(i, t, a)).encode("utf-8") + b"\n"
            for i, t, a in null_calls
        ),
        cwd=tmp_path,
    )
    assert cp_null.returncode == 0
    for line in cp_null.stdout.splitlines():
        res = json.loads(line)["result"]
        assert res["isError"] is False, res

    # 2. Wrong JSON types and unknown enum values uniformly return INVALID_ARGS with documented inner schema
    invalid_calls = [
        ("cad_inspect", {"file": str(dxf), "max_texts": "80"}),
        ("cad_inspect", {"file": str(dxf), "max_files": "5"}),
        ("cad_query", {"file": str(dxf), "limit": "10"}),
        ("cad_query", {"file": str(dxf), "group_by": "bogus_group"}),
        ("cad_match_symbol", {"file": str(dxf), "like_bbox": [0, 0, 50, 50], "min_score": "0.8"}),
        ("cad_measure", {"file": str(dxf), "only": "bogus_mode"}),
        ("cad_measure", {"file": str(dxf), "instances": True, "unit": "furlong"}),
        ("cad_measure", {"file": str(dxf), "scale": "20"}),
        ("cad_render", {"file": str(dxf), "out": str(tmp_path / "a.jpg"), "max_px": "1200"}),
        ("cad_render", {"file": str(dxf), "out": str(tmp_path / "a.jpg"), "format": "bmp"}),
        ("cad_render", {"file": str(dxf), "out": str(tmp_path / "a.jpg"), "cad_format": "step"}),
        ("cad_render", {"file": str(dxf), "out": str(tmp_path / "a.glb"), "chord_tol": "0.1"}),
        ("cad_frames", {"file": str(dxf), "theme": "neon_pink"}),
        ("cad_frames", {"file": str(dxf), "cad_format": "iges"}),
        ("cad_diff", {"file_a": str(dxf), "file_b": str(dxf), "theme": "bogus_theme"}),
        ("cad_audit", {"file": str(dxf), "domain": "unknown_domain"}),
    ]
    cp_bad = _run_mcp_batch(
        b"".join(
            json.dumps(_call_msg(idx, t, a)).encode("utf-8") + b"\n"
            for idx, (t, a) in enumerate(invalid_calls, start=10)
        ),
        cwd=tmp_path,
    )
    assert cp_bad.returncode == 0
    bad_replies = [json.loads(line) for line in cp_bad.stdout.splitlines() if line.strip()]
    assert len(bad_replies) == len(invalid_calls)
    for (tool, args), rep in zip(invalid_calls, bad_replies):
        res = rep["result"]
        assert res["isError"] is True, f"expected isError for {tool} {args}: {rep}"
        payload = json.loads(res["content"][0]["text"])
        assert payload["ok"] is False
        assert payload["error_code"] == "INVALID_ARGS", (tool, args, payload)
        assert isinstance(payload["error"], str) and payload["error"]
        assert payload["message"] == payload["error"]

    # 3. `maiyulao-cad schema` documents MCP validation, error envelope, security sandboxes & finite f64 contract
    top_sch = json.loads(
        subprocess.check_output([_cli_bin(), "schema", "--json"], env=_hermetic_env())
    )
    contract = top_sch["mcp_contract"]
    assert contract["framing"]["utf8_bom_stripped"] is True
    assert contract["framing"]["max_message_bytes"] == 32 * 1024 * 1024
    assert "null" in contract["parameter_validation"]["null_handling"].lower()
    assert "INVALID_ARGS" in contract["parameter_validation"]["type_coercion"]
    assert "INVALID_ARGS" in contract["parameter_validation"]["enum_validation"]
    err_req = set(contract["tool_error_envelope"]["inner_payload_schema"]["required"])
    assert {"ok", "error_code", "error"}.issubset(err_req)
    assert "f64" in contract["coordinate_precision_contract"]["numeric_type"]

    mcp_sch = json.loads(
        subprocess.check_output([_cli_bin(), "schema", "mcp", "--json"], env=_hermetic_env())
    )
    mcp_flags = {f["name"] for f in mcp_sch["flags"]}
    assert {"--profile", "--workspace", "--allow-external-output"}.issubset(mcp_flags)

    render_sch = json.loads(
        subprocess.check_output([_cli_bin(), "schema", "render", "--json"], env=_hermetic_env())
    )
    assert "overwrite" in render_sch["mcp_only_properties"]
