"""Budget recovery hints must not accidentally read a different drawing layout."""

import json
import os
from pathlib import Path
import shlex
import subprocess

import pytest

ezdxf = pytest.importorskip("ezdxf")
ROOT = Path(__file__).resolve().parents[1]
BIN = Path(
    os.environ.get("MAIYULAO_CAD_BIN")
    or os.environ.get("CAD_BIN")
    or ROOT / "rust/cadpeek_rs/target/release/maiyulao-cad"
).resolve()
PAPER = "Room's Schedule"


def run_cli(directory, *args, input=None):
    return subprocess.run(
        [str(BIN), *args],
        cwd=directory,
        input=input,
        capture_output=True,
        text=True,
        check=True,
        timeout=30,
    ).stdout


@pytest.fixture
def drawing(tmp_path):
    doc = ezdxf.new("R2010")
    doc.header["$TILEMODE"] = 0
    for layout, tag, count in (
        (doc.modelspace(), "MODEL", 120),
        (doc.layouts.new(PAPER), "PAPER", 95),
    ):
        for i in range(count):
            layout.add_text(f"{tag}_{i:03d}", height=0.75).set_placement((20, i * 5.0))
    path = tmp_path / "drawing.dxf"
    doc.saveas(path)
    return path


def test_pruned_text_hints_recover_same_layout(drawing):
    directory = drawing.parent

    def inspect(*args):
        return json.loads(run_cli(directory, "inspect", str(drawing), "--json", *args))["inspect"]

    # Without a layout flag the same drawing returns paper text, not model text.
    assert inspect()["active_layout"] == PAPER
    auto = inspect("--max-texts", "40", "--budget-tokens", "300")
    assert "--layout" not in shlex.split(auto["retrieval_hints"]["reload"])
    model = inspect("--layout", "Model", "--max-texts", "40", "--budget-tokens", "1500")
    assert model["active_layout"] == "Model" and model["texts_total"] == 120
    assert len(model["texts"]) < 40
    rich = shlex.split(model["retrieval_hints"]["texts"])
    assert rich[0] == "maiyulao-cad"
    recovered = json.loads(run_cli(directory, *rich[1:]))
    assert recovered["active_layout"] == "Model"
    assert len(recovered["entities"]) == 120
    assert all(row["text"].startswith("MODEL_") for row in recovered["entities"])

    flags = ["--layout", "all", "--max-texts", "40", "--budget-tokens", "300"]
    cli_layouts = inspect(*flags)["layouts_inspected"]
    requests = [
        {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2024-11-05", "capabilities": {},
            "clientInfo": {"name": "test", "version": "1"},
        }},
        {"jsonrpc": "2.0", "method": "notifications/initialized"},
        {"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
            "name": "cad_inspect", "arguments": {
                "file": str(drawing), "layout": "all", "max_texts": 40, "budget_tokens": 300,
            },
        }},
    ]
    reply = run_cli(directory, "mcp", input="".join(json.dumps(r) + "\n" for r in requests))
    result = next(r["result"] for line in reply.splitlines() if (r := json.loads(line)).get("id") == 2)
    assert not result.get("isError"), result
    mcp_layouts = json.loads(result["content"][0]["text"])["layouts_inspected"]
    cli_hints = {row["active_layout"]: row["retrieval_hints"] for row in cli_layouts}
    assert cli_hints == {row["active_layout"]: row["retrieval_hints"] for row in mcp_layouts}

    for layout, tag, expected in [("Model", "MODEL_", 120), (PAPER, "PAPER_", 95)]:
        compact = shlex.split(cli_hints[layout]["reload"])
        assert compact[compact.index("--layout") + 1] == layout
        recovered = json.loads(run_cli(directory, *compact))["inspect"]
        assert len(recovered["texts"]) == expected
        assert all(row["text"].startswith(tag) for row in recovered["texts"])


def test_budget_hint_uses_placeholder_for_shell_sensitive_layout(tmp_path):
    doc = ezdxf.new("R2010")
    name = "Schedule $5"
    layout = doc.layouts.new(name)
    for i in range(95):
        layout.add_text(f"PLAN_{i:03d}", height=0.75).set_placement((20, i * 5.0))
    drawing = tmp_path / "drawing.dxf"
    doc.saveas(drawing)

    result = json.loads(run_cli(
        tmp_path, "inspect", str(drawing), "--layout", name, "--max-texts", "40",
        "--budget-tokens", "300", "--json",
    ))["inspect"]
    assert result["active_layout"] == name
    hint = result["retrieval_hints"]["reload"]
    assert name not in hint
    assert shlex.split(hint)[-2:] == ["--layout", "REPLACE WITH EXACT LAYOUT NAME"]
