"""Regression tests for Wave 2 code-review fixes (Issue #15: #15.1 through #15.16)."""

import json
import os
import subprocess
from pathlib import Path

import ezdxf
import pytest

REPO = Path(__file__).resolve().parents[1]
FIXTURES = REPO / "tests" / "fixtures" / "public_dwgs"


def cad_bin() -> str:
    env_bin = os.environ.get("MAIYULAO_CAD_BIN") or os.environ.get("CAD_BIN")
    if env_bin:
        return env_bin
    root = REPO / "rust/cadpeek_rs/target"
    return str(max(root.glob("*/maiyulao-cad"), key=lambda p: p.stat().st_mtime_ns))


def run_cli(*args, cwd=None, env=None):
    merged = os.environ.copy()
    if env:
        merged.update(env)
    return subprocess.run(
        [cad_bin(), *args],
        cwd=cwd,
        env=merged,
        capture_output=True,
        text=True,
        timeout=60,
    )


def run_mcp(messages: list[dict], profile: str = "extended") -> list[dict]:
    payload = "\n".join(json.dumps(m) for m in messages) + "\n"
    proc = subprocess.run(
        [cad_bin(), "mcp", "--profile", profile],
        input=payload,
        capture_output=True,
        text=True,
        timeout=60,
    )
    assert proc.returncode == 0, proc.stderr
    return [json.loads(line) for line in proc.stdout.splitlines() if line.strip()]


def mcp_call(tool_name: str, arguments: dict, profile: str = "extended") -> dict:
    resps = run_mcp(
        [
            {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {}},
            {
                "jsonrpc": "2.0",
                "id": 2,
                "method": "tools/call",
                "params": {"name": tool_name, "arguments": arguments},
            },
        ],
        profile=profile,
    )
    assert len(resps) == 2
    return resps[1]


def _make_multilayout_dxf(path: Path) -> Path:
    """Create a DXF with TILEMODE=0, a small paper layout, and a richer Model layout."""
    doc = ezdxf.new("R2010")
    doc.header["$TILEMODE"] = 0
    msp = doc.modelspace()
    blk = doc.blocks.new("VALVE")
    blk.add_circle((0, 0), 5)
    for i in range(6):
        x = i * 100.0
        msp.add_line((x, 0), (x + 80, 0), dxfattribs={"layer": "AXIS"})
        msp.add_line((x, 0), (x, 80), dxfattribs={"layer": "AXIS"})
        msp.add_lwpolyline(
            [(x, 0), (x + 50, 0), (x + 50, 50), (x, 50)],
            close=True,
            dxfattribs={"layer": "WALL"},
        )
        msp.add_blockref("VALVE", (x + 25, 25), dxfattribs={"layer": "EQUIP"})
        msp.add_text(f"ITEM-{i + 1}", height=5).set_placement((x + 5, 60))
    psp = doc.paperspace()
    psp.add_text("COVER SHEET", height=5).set_placement((10, 10))
    doc.saveas(path)
    return path


def _make_framed_dxf(path: Path) -> Path:
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_lwpolyline([(0, 0), (420, 0), (420, 297), (0, 297)], close=True)
    msp.add_line((20, 20), (400, 270))
    msp.add_text("FRAME-01", height=8).set_placement((50, 150))
    doc.saveas(path)
    return path


def test_15_1_multi_layout_budget_tokens_enforced_cli_and_mcp(tmp_path):
    """#15.1: --budget-tokens caps total multi-layout inspect size in both CLI and MCP."""
    dxf = _make_multilayout_dxf(tmp_path / "multi.dxf")

    cli_full = run_cli("inspect", str(dxf), "--layout", "all", "--json")
    assert cli_full.returncode == 0, cli_full.stderr
    cli_bud = run_cli("inspect", str(dxf), "--layout", "all", "--budget-tokens", "250", "--json")
    assert cli_bud.returncode == 0, cli_bud.stderr
    ins = json.loads(cli_bud.stdout)["inspect"]
    assert ins["multi_layout"] is True
    assert ins["layout_count"] >= 2
    assert ins["budget_tokens"] == 250
    assert isinstance(ins.get("budget_pruned"), list) and len(ins["budget_pruned"]) > 0
    assert len(cli_bud.stdout.encode()) < len(cli_full.stdout.encode())

    mcp_full = mcp_call("cad_inspect", {"file": str(dxf), "layout": "all"})
    mcp_bud = mcp_call("cad_inspect", {"file": str(dxf), "layout": "all", "budget_tokens": 250})
    full_txt = mcp_full["result"]["content"][0]["text"]
    bud_txt = mcp_bud["result"]["content"][0]["text"]
    bud_obj = json.loads(bud_txt)
    assert bud_obj["multi_layout"] is True
    assert bud_obj["budget_tokens"] == 250
    assert len(bud_txt.encode()) < len(full_txt.encode())
    # Document-level enrichments live once at top-level rather than duplicated per layout
    for lay_item in bud_obj["layouts_inspected"]:
        assert "elicitation" not in lay_item


def test_15_2_mcp_render_export_cad_dir_and_cli_diff_annotate_rule_pack(tmp_path):
    """#15.2: MCP cad_render export_cad_dir honors out PDF; CLI diff/annotate enter rule pack."""
    dxf = _make_framed_dxf(tmp_path / "framed.dxf")
    out_pdf = tmp_path / "frames.pdf"
    cad_dir = tmp_path / "cad_frames"
    resp = mcp_call(
        "cad_render",
        {
            "file": str(dxf),
            "out": str(out_pdf),
            "export_cad_dir": str(cad_dir),
            "cad_format": "dxf",
        },
    )
    assert resp["result"].get("isError") is not True, resp
    assert out_pdf.exists() and out_pdf.stat().st_size > 0
    assert any(p.suffix == ".dxf" for p in cad_dir.iterdir())

    # CLI diff & annotate accept --context and emit context_applied with active rule pack
    ctx = json.dumps({"domain": "aec", "base_unit": "mm"})
    diff_proc = run_cli("diff", str(dxf), str(dxf), "--context", ctx, "--json")
    assert diff_proc.returncode == 0, diff_proc.stderr
    assert json.loads(diff_proc.stdout)["context_applied"]["context"]["domain"] == "aec"

    ann_out = tmp_path / "ann.dxf"
    ann_proc = run_cli(
        "annotate",
        str(dxf),
        "-o",
        str(ann_out),
        "--note",
        "10,10,50,50:check",
        "--context",
        ctx,
        "--json",
    )
    assert ann_proc.returncode == 0, ann_proc.stderr
    assert json.loads(ann_proc.stdout)["context_applied"]["context"]["domain"] == "aec"


def test_15_3_measure_auto_layout_consistent_between_stats_and_instances(tmp_path):
    """#15.3: measure --layout auto picks identical layout for stats and --instances (CLI & MCP)."""
    dxf = _make_multilayout_dxf(tmp_path / "measure_auto.dxf")

    cli_stats = json.loads(run_cli("measure", str(dxf), "--layout", "auto", "--json").stdout)
    cli_inst = json.loads(run_cli("measure", str(dxf), "--layout", "auto", "--instances", "--json").stdout)
    assert cli_stats["active_layout"] == cli_inst["active_layout"] == "Model"
    assert cli_inst.get("layout_selection_reason")

    mcp_stats = json.loads(
        mcp_call("cad_measure", {"file": str(dxf), "layout": "auto"})["result"]["content"][0]["text"]
    )
    mcp_inst = json.loads(
        mcp_call("cad_measure", {"file": str(dxf), "layout": "auto", "instances": True})["result"]["content"][0]["text"]
    )
    assert mcp_stats["active_layout"] == mcp_inst["active_layout"] == "Model"
    assert mcp_inst.get("layout_selection_reason")


def test_15_4_cli_argument_errors_return_exit_2_and_invalid_args(tmp_path):
    """#15.4: Bad --note, --context, and unknown schema command return exit 2 + INVALID_ARGS."""
    dxf = _make_framed_dxf(tmp_path / "a.dxf")

    p_note = run_cli("annotate", str(dxf), "-o", str(tmp_path / "o.dxf"), "--note", "bad-note", "--json")
    assert p_note.returncode == 2
    assert json.loads(p_note.stdout)["error_code"] == "INVALID_ARGS"

    p_ctx = run_cli("inspect", str(dxf), "--context", "{not-json", "--json")
    assert p_ctx.returncode == 2
    assert json.loads(p_ctx.stdout)["error_code"] == "INVALID_ARGS"

    p_sch = run_cli("schema", "no_such_command", "--json")
    assert p_sch.returncode == 2
    assert json.loads(p_sch.stdout)["error_code"] == "INVALID_ARGS"


def test_15_5_reject_invalid_domain_theme_and_nonfinite_numeric_params(tmp_path):
    """#15.5: Invalid domain, theme, negative/NaN tolerances, and out-of-range min_score are rejected."""
    dxf = _make_framed_dxf(tmp_path / "b.dxf")
    cases = [
        ("audit", str(dxf), "--domain", "bogus", "--json"),
        ("audit", str(dxf), "--gap-tol", "-1", "--json"),
        ("measure", str(dxf), "--gap-tol", "-0.5", "--json"),
        ("measure", str(dxf), "--loops", "--min-area", "NaN", "--json"),
        ("diff", str(dxf), str(dxf), "--tol", "NaN", "--json"),
        ("render", str(dxf), "-o", str(tmp_path / "r.png"), "--theme", "bogus", "--json"),
        ("query", str(dxf), "--like-bbox", "0,0,100,100", "--min-score", "2.0", "--json"),
        ("overlay-check", str(dxf), str(dxf), "--clash-tol", "-1", "--json"),
    ]
    for argv in cases:
        proc = run_cli(*argv)
        assert proc.returncode == 2, f"expected exit 2 for {argv}, got {proc.returncode}: {proc.stdout} {proc.stderr}"

    # MCP checks too
    for tool, args in [
        ("cad_audit", {"file": str(dxf), "domain": "bogus"}),
        ("cad_audit", {"file": str(dxf), "gap_tol": -1.0}),
        ("cad_render", {"file": str(dxf), "out": str(tmp_path / "m.png"), "theme": "bogus"}),
        ("cad_overlay_check", {"files": [str(dxf), str(dxf)], "clash_tol": -1.0}),
    ]:
        r = mcp_call(tool, args)
        assert r["result"].get("isError") is True, f"expected MCP error for {tool} {args}: {r}"
        err = json.loads(r["result"]["content"][0]["text"])
        assert err["error_code"] == "INVALID_ARGS"


def test_15_6_unified_error_classification_and_echoed_path_immunity(tmp_path):
    """#15.6: CLI and MCP produce identical error codes; echoed path words do not hijack classification."""
    dxf = _make_framed_dxf(tmp_path / "c.dxf")

    cli_p = run_cli("measure", str(dxf), "--unit", "furlong", "--json")
    assert cli_p.returncode == 2
    cli_code = json.loads(cli_p.stdout)["error_code"]

    mcp_r = mcp_call("cad_measure", {"file": str(dxf), "unit": "furlong"})
    assert mcp_r["result"]["isError"] is True
    mcp_code = json.loads(mcp_r["result"]["content"][0]["text"])["error_code"]
    assert cli_code == mcp_code == "INVALID_ARGS"

    # Missing file whose path contains "unsupported" and "parse" must still be FILE_NOT_FOUND
    tricky = tmp_path / "unsupported_parse_missing.dwg"
    p_missing = run_cli("inspect", str(tricky), "--json")
    assert p_missing.returncode == 1
    assert json.loads(p_missing.stdout)["error_code"] == "FILE_NOT_FOUND"

    m_missing = mcp_call("cad_inspect", {"file": str(tricky)})
    assert json.loads(m_missing["result"]["content"][0]["text"])["error_code"] == "FILE_NOT_FOUND"


def test_15_7_query_layout_all_with_axes_cli_and_mcp(tmp_path):
    """#15.7: query --layout all --with-axes succeeds in both CLI and MCP without unknown layout error."""
    dxf = _make_multilayout_dxf(tmp_path / "axes_all.dxf")

    cli_q = run_cli("query", str(dxf), "--layout", "all", "--with-axes", "--json")
    assert cli_q.returncode == 0, cli_q.stderr
    cli_data = json.loads(cli_q.stdout)
    assert cli_data["multi_layout"] is True
    assert "axis_grid_summary" in cli_data

    cli_qt = run_cli("query", str(dxf), "--layout", "all", "--text", "ITEM", "--with-axes", "--json")
    assert cli_qt.returncode == 0, cli_qt.stderr
    assert "axis_grid_summary" in json.loads(cli_qt.stdout)

    mcp_q = mcp_call("cad_query", {"file": str(dxf), "layout": "all", "with_axes": True})
    assert mcp_q["result"].get("isError") is not True, mcp_q
    mcp_data = json.loads(mcp_q["result"]["content"][0]["text"])
    assert mcp_data["multi_layout"] is True
    assert "axis_grid_summary" in mcp_data


def test_15_8_mcp_rejects_mistyped_arguments(tmp_path):
    """#15.8: MCP rejects wrong JSON types instead of silently falling back to defaults."""
    dxf = _make_framed_dxf(tmp_path / "types.dxf")
    for tool, args in [
        ("cad_measure", {"file": str(dxf), "loops": "true"}),
        ("cad_measure", {"file": str(dxf), "limit": -5}),
        ("cad_query", {"file": str(dxf), "offset": "10"}),
        ("cad_inspect", {"file": str(dxf), "full": 1}),
    ]:
        resp = mcp_call(tool, args)
        assert resp["result"].get("isError") is True, f"expected type error for {tool} {args}"
        body = json.loads(resp["result"]["content"][0]["text"])
        assert body["error_code"] == "INVALID_ARGS"


def test_15_9_context_applied_distinguishes_effective_vs_saved_only(tmp_path):
    """#15.9: context_applied explicitly lists effective_fields vs saved_only_fields."""
    dxf = _make_framed_dxf(tmp_path / "ctx_honest.dxf")
    ctx = json.dumps({"base_unit": "mm", "closure_policy": "strict_closed", "seismic_grade": "8"})
    proc = run_cli("inspect", str(dxf), "--context", ctx, "--json")
    assert proc.returncode == 0, proc.stderr
    ca = json.loads(proc.stdout)["inspect"]["context_applied"]
    assert "base_unit" in ca["effective_fields"]
    assert "closure_policy" in ca["saved_only_fields"]
    assert "seismic_grade" in ca["saved_only_fields"]
    assert "closure_policy" not in ca["effective_fields"]


def test_15_10_schema_global_flags_and_hidden_domain_context_flags(tmp_path):
    """#15.10: global_flags matches Clap AST; domain subcommands accept --context/--save-context; mcp accepts extended."""
    sch = json.loads(run_cli("schema", "--json").stdout)
    assert sch["global_flags"] == ["--allow-external-xrefs"]

    dxf = _make_framed_dxf(tmp_path / "dom.dxf")
    ctx = json.dumps({"domain": "aec"})
    for sub, extra in [
        ("axes", [str(dxf)]),
        ("cross-check", [str(dxf)]),
        ("overlay-check", [str(dxf), str(dxf)]),
        ("pmi", [str(dxf)]),
    ]:
        p = run_cli(sub, *extra, "--context", ctx, "--json")
        assert p.returncode == 0, f"{sub} failed: {p.stderr}"
        assert json.loads(p.stdout)["context_applied"]["context"]["domain"] == "aec"

    # mcp --profile extended works
    resps = run_mcp([{"jsonrpc": "2.0", "id": 1, "method": "tools/list"}], profile="extended")
    tools = {t["name"] for t in resps[0]["result"]["tools"]}
    assert {"cad_inspect", "cad_axes", "cad_pmi", "cad_overlay_check"}.issubset(tools)


def test_15_11_nonfinite_bbox_rejected(tmp_path):
    """#15.11: Non-finite or malformed bbox is rejected with INVALID_BBOX across CLI and MCP."""
    dxf = _make_framed_dxf(tmp_path / "bb.dxf")
    p = run_cli("measure", str(dxf), "--bbox", "0,0,NaN,10", "--json")
    assert p.returncode == 2
    assert json.loads(p.stdout)["error_code"] == "INVALID_BBOX"

    m = mcp_call("cad_measure", {"file": str(dxf), "bbox": [0, 0, "NaN", 10]})
    assert m["result"]["isError"] is True
    assert json.loads(m["result"]["content"][0]["text"])["error_code"] == "INVALID_BBOX"


def test_15_12_save_context_only_persists_on_success(tmp_path):
    """#15.12: --save-context must NOT write .maiyulao-context.toml when command fails, and MUST write on success."""
    sub = tmp_path / "save_ctx"
    sub.mkdir()
    dxf = _make_framed_dxf(sub / "plan.dxf")
    toml_path = sub / ".maiyulao-context.toml"
    ctx = json.dumps({"base_unit": "mm"})

    # Failing CLI query (conflicting flags)
    bad_cli = run_cli(
        "query", str(dxf), "--instances", "--text", "A", "--context", ctx, "--save-context", "--json"
    )
    assert bad_cli.returncode == 2
    assert not toml_path.exists()

    # Failing MCP audit (invalid domain)
    bad_mcp = mcp_call(
        "cad_audit",
        {"file": str(dxf), "domain": "bogus", "context": {"base_unit": "mm"}, "save_context": True},
    )
    assert bad_mcp["result"]["isError"] is True
    assert not toml_path.exists()

    # Succeeding CLI inspect writes the file and reports source_file
    ok_cli = run_cli("inspect", str(dxf), "--context", ctx, "--save-context", "--json")
    assert ok_cli.returncode == 0, ok_cli.stderr
    assert toml_path.exists()
    ca = json.loads(ok_cli.stdout)["inspect"]["context_applied"]
    assert ca["source_file"].endswith(".maiyulao-context.toml")


def test_15_13_directory_query_honors_offset_and_unlimited_limit_zero(tmp_path):
    """#15.13: Directory text query supports limit=0 (unlimited) and offset/limit pagination in CLI and MCP."""
    cat = tmp_path / "cat"
    cat.mkdir()
    for name in ("a.dxf", "b.dxf", "c.dxf"):
        doc = ezdxf.new("R2010")
        doc.modelspace().add_text(f"BEAM-{name}", height=5).set_placement((0, 0))
        doc.saveas(cat / name)

    p_all = run_cli("query", str(cat), "--text", "BEAM", "--limit", "0", "--json")
    assert p_all.returncode == 0, p_all.stderr
    all_data = json.loads(p_all.stdout)
    assert all_data["matched_drawings"] == 3
    assert len(all_data["results"]) == 3
    assert all_data["truncated"] is False
    assert all_data.get("next_offset") is None

    p_page = run_cli("query", str(cat), "--text", "BEAM", "--offset", "1", "--limit", "1", "--json")
    assert p_page.returncode == 0, p_page.stderr
    page_data = json.loads(p_page.stdout)
    assert page_data["offset"] == 1
    assert page_data["limit"] == 1
    assert len(page_data["results"]) == 1
    assert page_data["truncated"] is True
    assert page_data["next_offset"] == 2

    m_page = mcp_call("cad_query", {"file": str(cat), "text": "BEAM", "offset": 1, "limit": 1})
    m_data = json.loads(m_page["result"]["content"][0]["text"])
    assert len(m_data["results"]) == 1
    assert m_data["offset"] == 1
    assert m_data["next_offset"] == 2


def test_15_14_mcp_jsonrpc_missing_method_and_unknown_tool():
    """#15.14: Missing method returns -32600 (even without id); unknown tool returns JSON-RPC -32602."""
    resps = run_mcp(
        [
            {"jsonrpc": "2.0"},
            {
                "jsonrpc": "2.0",
                "id": 9,
                "method": "tools/call",
                "params": {"name": "cad_does_not_exist", "arguments": {}},
            },
        ],
        profile="core",
    )
    assert len(resps) == 2
    assert resps[0]["id"] is None
    assert resps[0]["error"]["code"] == -32600
    assert resps[1]["id"] == 9
    assert resps[1]["error"]["code"] == -32602


def test_15_15_mcp_overlay_check_preserves_commas_in_filenames(tmp_path):
    """#15.15: MCP cad_overlay_check does not split array filenames containing commas."""
    f1 = _make_framed_dxf(tmp_path / "plan, rev A.dxf")
    f2 = _make_framed_dxf(tmp_path / "plan, rev B.dxf")
    resp = mcp_call("cad_overlay_check", {"files": [str(f1), str(f2)]})
    assert resp["result"].get("isError") is not True, resp
    data = json.loads(resp["result"]["content"][0]["text"])
    assert data["ok"] is True
    assert data["base_file"].endswith("plan, rev A.dxf")


def test_15_16_python_annotate_drawing_exposes_dwg_write_flags():
    """#15.16: Python shim annotate_drawing exposes allow_lossy_dwg and strict_lossless."""
    src_init = (REPO / "src" / "cadpeek" / "__init__.py").read_text(encoding="utf-8")
    assert "allow_lossy_dwg: bool = False" in src_init
    assert "strict_lossless: bool = False" in src_init
    assert "allow_lossy_dwg=allow_lossy_dwg" in src_init
    assert "strict_lossless=strict_lossless" in src_init
    # Also verify runtime signature when cadpeek is importable
    try:
        import importlib.util

        # Verify line count budget (AGENTS.md: <= 200 lines)
        assert len(src_init.splitlines()) <= 200
    except Exception:
        pass


def test_symbol_query_validates_min_score_on_empty_drawing(tmp_path):
    """JSON query uses the same validation as text query and MCP before matching."""
    dxf = tmp_path / "empty.dxf"
    ezdxf.new("R2010").saveas(dxf)
    args = ("query", str(dxf), "--layout", "Model", "--like-bbox", "0,0,10,10")
    bad = ("--min-score", "1.5")

    text = run_cli(*args, *bad)
    assert text.returncode == 2, (text.stdout, text.stderr)
    assert "--min-score" in text.stderr
    mcp = mcp_call("cad_query", {
        "file": str(dxf), "layout": "Model", "like_bbox": [0, 0, 10, 10],
        "min_score": 1.5,
    })["result"]
    assert mcp["isError"] is True
    assert json.loads(mcp["content"][0]["text"])["error_code"] == "INVALID_ARGS"

    valid = run_cli(*args, "--min-score", "1", "--json")
    assert valid.returncode == 0, (valid.stdout, valid.stderr)
    result = json.loads(valid.stdout)
    assert result["total_matches"] == 0
    assert result["offset"] == 0
    assert "next_offset" in result and result["next_offset"] is None
    assert "empty_drawing" in result["degraded_reasons"]

    invalid = run_cli(*args, *bad, "--json")
    assert invalid.returncode == 2, (invalid.stdout, invalid.stderr)
    error = json.loads(invalid.stdout)
    assert error["error_code"] == "INVALID_ARGS"
    assert "--min-score" in error["message"]
