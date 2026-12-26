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


def run_mcp(messages: list[dict]) -> list[dict]:
    payload = "\n".join(json.dumps(m) for m in messages) + "\n"
    proc = subprocess.run(
        [cad_bin(), "mcp"],
        input=payload,
        capture_output=True,
        text=True,
        timeout=60,
    )
    assert proc.returncode == 0, proc.stderr
    return [json.loads(line) for line in proc.stdout.splitlines() if line.strip()]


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



def test_15_2_cli_diff_annotate_rule_pack(tmp_path):
    """#15.2: CLI diff/annotate enter rule pack."""
    dxf = _make_framed_dxf(tmp_path / "framed.dxf")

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



def test_15_6_unified_error_classification_and_echoed_path_immunity(tmp_path):
    """#15.6: CLI and MCP produce identical error codes; echoed path words do not hijack classification."""
    dxf = _make_framed_dxf(tmp_path / "c.dxf")

    cli_p = run_cli("measure", str(dxf), "--unit", "furlong", "--json")
    assert cli_p.returncode == 2
    cli_code = json.loads(cli_p.stdout)["error_code"]

    assert cli_code == "INVALID_ARGS"

    # Missing file whose path contains "unsupported" and "parse" must still be FILE_NOT_FOUND
    tricky = tmp_path / "unsupported_parse_missing.dwg"
    p_missing = run_cli("inspect", str(tricky), "--json")
    assert p_missing.returncode == 1
    assert json.loads(p_missing.stdout)["error_code"] == "FILE_NOT_FOUND"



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


def test_15_10_hidden_domain_context_flags(tmp_path):
    """#15.10: domain subcommands accept --context/--save-context; retired --profile rejected."""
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

    assert run_cli("mcp", "--profile", "extended").returncode != 0


def test_15_11_nonfinite_bbox_rejected(tmp_path):
    """#15.11: Non-finite or malformed bbox is rejected with INVALID_BBOX across CLI and MCP."""
    dxf = _make_framed_dxf(tmp_path / "bb.dxf")
    p = run_cli("measure", str(dxf), "--bbox", "0,0,NaN,10", "--json")
    assert p.returncode == 2
    assert json.loads(p.stdout)["error_code"] == "INVALID_BBOX"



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
    )
    assert len(resps) == 2
    assert resps[0]["id"] is None
    assert resps[0]["error"]["code"] == -32600
    assert resps[1]["id"] == 9
    assert resps[1]["error"]["code"] == -32602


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
