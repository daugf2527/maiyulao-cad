"""End-to-end integration tests for Stage-2 Unified Workspace Wiring (v11.1.0).

Covers:
1. Unitless DXF `measure --json` epistemic `elicitation` (`base_unit`),
   `--context '{"base_unit":"mm"}' --save-context` writing `.maiyulao-context.toml`,
   `units_source == "context_verified"` + `total_net_area_m2`, and folder auto-discovery.
2. `render` on a unitless layer-`0` DXF emitting 0 elicitation questions.
3. `audit <dxf> --standards <rules.toml> --lisp '(sslength (ssget "X"))' --json`
   returning `standards_audit` (`compliance_rule_results`), `lisp_probe`, and `db_integrity`.
4. `audit` on `blocks_and_tables_-_metric.dwg` with `--standards canteen.dwg`
   returning real `standards_audit.compliance_score`.
5. Multi-sheet directory `audit <dir> --json` detecting `CrossSheetContradiction`
   (M1021 schedule qty 3 vs plan qty 2) and `DanglingCalloutRef` (`3/J-99`) via `ProjectGraph`.
6. MCP stdio `tools/call` for `cad_measure` with `"context": {"base_unit": "mm"}` and
   `cad_audit` with `"lisp"`.
"""
from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path

import ezdxf
import pytest

REPO_ROOT = Path(__file__).resolve().parents[1]
BIN = Path(
    os.environ.get("CADPEEK_CLI_BIN")
    or str(REPO_ROOT / "rust" / "cadpeek_rs" / "target" / "release" / "maiyulao-cad")
)
PUBLIC_DWGS = REPO_ROOT / "tests" / "fixtures" / "public_dwgs"


def _run_cli(*args: str, timeout: int = 45) -> dict:
    proc = subprocess.run(
        [str(BIN), *[str(a) for a in args]],
        capture_output=True,
        text=True,
        timeout=timeout,
        check=False,
    )
    assert proc.returncode == 0, (
        f"CLI failed (rc={proc.returncode}): {args}\n"
        f"STDOUT:\n{proc.stdout[:1200]}\nSTDERR:\n{proc.stderr[:1200]}"
    )
    return json.loads(proc.stdout)


def _make_unitless_room_dxf(path: Path) -> None:
    """Create a clean unitless ($INSUNITS=0) 4000x3000 closed room rectangle on layer 0."""
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 0
    msp = doc.modelspace()
    msp.add_lwpolyline(
        [(0, 0), (4000, 0), (4000, 3000), (0, 3000)],
        close=True,
        dxfattribs={"layer": "0"},
    )
    msp.add_text("ROOM 101", dxfattribs={"insert": (1500, 1500), "height": 250, "layer": "0"})
    doc.saveas(path)


@pytest.mark.parametrize("axes", [False, True])
def test_query_text_page_preserves_alias_and_context(tmp_path: Path, axes: bool) -> None:
    path = tmp_path / "query.dxf"
    _make_unitless_room_dxf(path)
    args = ["query", str(path), "--json", "--layout", "Model", "--text", "ROOM",
            "--context", '{"base_unit":"mm"}', "--limit", "1"]
    if axes:
        args.append("--with-axes")
    first = _run_cli(*args)
    assert first["context_applied"]["context"]["base_unit"] == "mm"
    assert first["query"] == "ROOM"
    assert first["hit_count"] == first["returned_hits"] == first["returned"] == 1
    assert first["hits"][0]["handle"] == first["entities"][0]["handle"]
    assert first["hits"][0]["text"] == "ROOM 101"
    if not axes:
        assert first["hits"] == first["entities"]
    empty = _run_cli(*args, "--offset", "1")
    assert empty["hit_count"] == 1 and empty["returned_hits"] == 0
    assert empty["hits"] == empty["entities"] == []
    assert empty["snapshot_version"] == first["snapshot_version"]


def test_1_unitless_measure_elicitation_save_context_and_autodiscovery(tmp_path: Path) -> None:
    dxf = tmp_path / "unitless_room.dxf"
    _make_unitless_room_dxf(dxf)

    # 1a. Initial measure without context emits non-blocking base_unit elicitation
    m1 = _run_cli("measure", str(dxf), "--json")
    assert m1["ok"] is True
    elicit = m1.get("elicitation")
    assert elicit is not None, f"expected elicitation envelope on unitless DXF: {m1}"
    assert elicit["blocking"] is False
    q_ids = [q["id"] for q in elicit["questions"]]
    assert "base_unit" in q_ids
    assert m1.get("total_net_area_m2") is None

    # 1b. Answer via --context '{"base_unit":"mm"}' --save-context
    m2 = _run_cli(
        "measure",
        str(dxf),
        "--context",
        '{"base_unit":"mm"}',
        "--save-context",
        "--json",
    )
    assert m2["ok"] is True
    assert m2.get("units_source") == "context_verified"
    assert m2.get("total_net_area_m2") == pytest.approx(12.0, rel=1e-3)
    assert "overlapping_block_duplicates_count" in m2
    ctx_file = tmp_path / ".maiyulao-context.toml"
    assert ctx_file.is_file(), ".maiyulao-context.toml must be persisted by --save-context"
    assert 'base_unit = "mm"' in ctx_file.read_text(encoding="utf-8")

    # 1c. Subsequent measure in the same folder auto-discovers .maiyulao-context.toml
    m3 = _run_cli("measure", str(dxf), "--json")
    assert m3["ok"] is True
    assert m3.get("units_source") == "context_verified"
    assert m3.get("total_net_area_m2") == pytest.approx(12.0, rel=1e-3)
    elicit3 = m3.get("elicitation")
    q_ids3 = [q["id"] for q in (elicit3 or {}).get("questions", [])]
    assert "base_unit" not in q_ids3
    assert (m3.get("context_applied") or {}).get("context", {}).get("base_unit") == "mm"


def test_2_render_unitless_layer_zero_emits_zero_elicitation(tmp_path: Path) -> None:
    dxf = tmp_path / "unitless_zero.dxf"
    _make_unitless_room_dxf(dxf)
    out_jpg = tmp_path / "preview.jpg"

    res = _run_cli("render", str(dxf), "-o", str(out_jpg), "--json")
    assert res["ok"] is True
    assert out_jpg.is_file() and out_jpg.stat().st_size > 0
    elicit = res.get("elicitation")
    assert elicit is None or len(elicit.get("questions", [])) == 0


def test_3_audit_standards_toml_and_autolisp_probe(tmp_path: Path) -> None:
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4
    doc.layers.add("A-WALL", color=1)
    doc.layers.add("ROGUE_LAYER", color=3)
    msp = doc.modelspace()
    msp.add_line((0, 0), (3000, 0), dxfattribs={"layer": "A-WALL"})
    msp.add_line((0, 0), (0, 2000), dxfattribs={"layer": "ROGUE_LAYER"})
    msp.add_circle((1500, 1000), 300, dxfattribs={"layer": "A-WALL"})
    dxf = tmp_path / "audit_sample.dxf"
    doc.saveas(dxf)

    rules_toml = tmp_path / "rules.toml"
    rules_toml.write_text(
        """
[meta]
pack_name = "Test Institute Rules"

[[compliance_rules]]
id = "MAX-ROGUE-LAYERS"
target = "document"
metric = "non_standard_layers_count"
max = 0.0

[[compliance_rules]]
id = "FIRE-DOOR-MIN-WIDTH"
target = "door_window"
assert_min_width_mm = 900.0
""".strip()
        + "\n",
        encoding="utf-8",
    )

    res = _run_cli(
        "audit",
        str(dxf),
        "--standards",
        str(rules_toml),
        "--lisp",
        '(sslength (ssget "X"))',
        "--json",
    )
    assert res["ok"] is True
    sa = res.get("standards_audit")
    assert sa is not None, f"missing standards_audit: {res.keys()}"
    assert isinstance(sa.get("compliance_rule_results"), list)
    assert len(sa["compliance_rule_results"]) >= 2

    lp = res.get("lisp_probe")
    assert lp is not None, f"missing lisp_probe: {res.keys()}"
    assert lp["ok"] is True
    assert lp["value"] == 3
    assert lp["steps_used"] > 0
    assert "db_integrity" in res
    assert "overlapping_block_duplicates" in res


def test_4_audit_real_binary_dwg_against_dwg_standard() -> None:
    target_dwg = PUBLIC_DWGS / "blocks_and_tables_-_metric.dwg"
    std_dwg = PUBLIC_DWGS / "canteen.dwg"
    assert target_dwg.is_file() and std_dwg.is_file()

    res = _run_cli("audit", str(target_dwg), "--standards", str(std_dwg), "--json")
    assert res["ok"] is True
    sa = res.get("standards_audit")
    assert sa is not None
    score = sa.get("compliance_score")
    assert isinstance(score, (int, float))
    assert 0.0 <= score <= 100.0


def test_5_multisheet_directory_audit_detects_contradiction_and_dangling_callout(
    tmp_path: Path,
) -> None:
    proj_dir = tmp_path / "two_sheet_proj"
    proj_dir.mkdir()

    # Sheet 1: Door schedule declaring M1021 qty = 3
    sched = ezdxf.new("R2010")
    sm = sched.modelspace()
    sm.add_text("图号: A-01", dxfattribs={"insert": (800, 20), "height": 5, "layer": "TB"})
    sm.add_text("图名: 门窗表", dxfattribs={"insert": (800, 40), "height": 8, "layer": "TB"})
    sm.add_text("编号", dxfattribs={"insert": (50, 400), "height": 4, "layer": "SCHED"})
    sm.add_text("规格", dxfattribs={"insert": (150, 400), "height": 4, "layer": "SCHED"})
    sm.add_text("数量", dxfattribs={"insert": (250, 400), "height": 4, "layer": "SCHED"})
    sm.add_text("M1021", dxfattribs={"insert": (50, 380), "height": 4, "layer": "SCHED"})
    sm.add_text("1000x2100", dxfattribs={"insert": (150, 380), "height": 4, "layer": "SCHED"})
    sm.add_text("3", dxfattribs={"insert": (250, 380), "height": 4, "layer": "SCHED"})
    sched.saveas(proj_dir / "A-01_schedule.dxf")

    # Sheet 2: Floor plan with only 2 x M1021 doors + dangling detail callout 3/J-99
    plan = ezdxf.new("R2010")
    pm = plan.modelspace()
    pm.add_text("图号: A-101", dxfattribs={"insert": (800, 20), "height": 5, "layer": "TB"})
    pm.add_text("图名: 1F平面图", dxfattribs={"insert": (800, 40), "height": 8, "layer": "TB"})
    pm.add_text("M1021", dxfattribs={"insert": (100, 100), "height": 3, "layer": "DOOR"})
    pm.add_text("M1021", dxfattribs={"insert": (200, 100), "height": 3, "layer": "DOOR"})
    pm.add_circle((350, 200), 15, dxfattribs={"layer": "CALLOUT"})
    pm.add_text("3", dxfattribs={"insert": (350, 205), "height": 4, "layer": "CALLOUT"})
    pm.add_text("J-99", dxfattribs={"insert": (350, 193), "height": 4, "layer": "CALLOUT"})
    plan.saveas(proj_dir / "A-101_plan.dxf")

    res = _run_cli("audit", str(proj_dir), "--json")
    assert res["ok"] is True
    assert res["mode"] == "project_graph"
    assert res["sheets_count"] == 2
    assert res["contradictions_count"] >= 1
    assert res["dangling_callouts_count"] >= 1

    pg = res["project_graph"]
    assert any(
        c.get("tag") == "M1021" for c in pg.get("cross_sheet_contradictions", [])
    ), f"expected M1021 contradiction in {pg}"
    assert any(
        d.get("target_drawing_no") == "J-99" for d in pg.get("dangling_callout_refs", [])
    ), f"expected J-99 dangling callout in {pg}"


def test_6_mcp_stdio_measure_context_and_audit_lisp_and_doctor(tmp_path: Path) -> None:
    # Verify doctor lists all 4 new workspace crates
    doc_info = _run_cli("doctor", "--json")
    engines = doc_info.get("engines", {})
    for key in ("cad_plugin_api", "cad_enablers", "cad_standards", "cad_sidecar"):
        assert key in engines, f"doctor missing engine key '{key}': {engines}"

    dxf = tmp_path / "mcp_unitless.dxf"
    _make_unitless_room_dxf(dxf)

    reqs = [
        {
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocolVersion": "2025-11-25"},
        },
        {
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "cad_eval",
                "arguments": {
                    "code": f'return cad.measure({json.dumps(dxf.name)}, {{context: {{base_unit: "mm"}}}});',
                },
            },
        },
        {
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "cad_eval",
                "arguments": {
                    "code": f'return cad.audit({json.dumps(dxf.name)}, {{lisp: \'(sslength (ssget "X"))\'}});',
                },
            },
        },
    ]
    stdin_payload = "\n".join(json.dumps(r) for r in reqs) + "\n"
    proc = subprocess.run(
        [str(BIN), "mcp", "--workspace", str(tmp_path)],
        input=stdin_payload,
        capture_output=True,
        text=True,
        timeout=30,
        check=True,
    )
    lines = [ln for ln in proc.stdout.splitlines() if ln.strip()]
    assert len(lines) == 3, f"expected 3 JSON-RPC responses, got {len(lines)}: {proc.stdout}"
    responses = {json.loads(ln)["id"]: json.loads(ln) for ln in lines}

    # Check cad_eval measure with context={"base_unit": "mm"}
    r2 = responses[2]["result"]
    assert r2["isError"] is False
    body2 = json.loads(r2["content"][0]["text"])["result"]
    assert body2["ok"] is True
    assert body2["units_source"] == "context_verified"
    assert body2["total_net_area_m2"] == pytest.approx(12.0, rel=1e-3)

    # Check cad_eval audit with lisp
    r3 = responses[3]["result"]
    assert r3["isError"] is False
    body3 = json.loads(r3["content"][0]["text"])["result"]
    assert body3["ok"] is True
    assert body3["lisp_probe"]["ok"] is True
    assert body3["lisp_probe"]["value"] == 2
