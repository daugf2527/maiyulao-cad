"""A live drawing-directory search should show the term it matched."""

import json
import os
from pathlib import Path
import subprocess

import ezdxf
import pytest


ROOT = Path(__file__).resolve().parents[1]
BIN = Path(
    os.environ.get("MAIYULAO_CAD_BIN")
    or os.environ.get("CAD_BIN")
    or ROOT / "rust/cadpeek_rs/target/release/maiyulao-cad"
).resolve()
HEAD = "EARLY-TAG " + "钢梁节点 " * 47
TAIL = " LATE-REV-419"
BODY = HEAD + TAIL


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
def directory(tmp_path):
    doc = ezdxf.new("R2010")
    doc.modelspace().add_mtext(BODY, dxfattribs={"insert": (20, 10), "char_height": 1})
    doc.saveas(tmp_path / "long-note.dxf")
    return tmp_path


def search_both(directory, query, regex):
    flags = ["--regex"] if regex else []
    cli = json.loads(run_cli(directory, "query", str(directory), "--text", query, *flags, "--json"))
    requests = [
        {"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
            "protocolVersion": "2024-11-05", "capabilities": {},
            "clientInfo": {"name": "catalog-snippets", "version": "1"},
        }},
        {"jsonrpc": "2.0", "method": "notifications/initialized"},
        {"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {
            "name": "cad_query", "arguments": {
                "file": str(directory), "text": query, "regex": regex,
            },
        }},
    ]
    reply = run_cli(directory, "mcp", input="".join(json.dumps(r) + "\n" for r in requests))
    result = next(r["result"] for line in reply.splitlines() if (r := json.loads(line)).get("id") == 2)
    assert not result.get("isError"), result
    mcp = json.loads(result["content"][0]["text"])
    assert cli["results"] == mcp["results"]
    assert cli["matched_drawings"] == mcp["matched_drawings"] == 1
    assert cli["total_hits"] == mcp["total_hits"] > 0
    return cli["results"][0]


@pytest.mark.parametrize(("query", "regex"), [("late-rev-419", False), (r"late-rev-\d+$", True)])
def test_late_match_remains_visible(directory, query, regex):
    result = search_both(directory, query, regex)
    assert result["matched_snippet"] == result["matches"][0]["snippet"]
    snippet = result["matched_snippet"]
    assert snippet.startswith("…")
    assert snippet.endswith("LATE-REV-419")
    assert len(snippet) <= 200


def test_early_match_keeps_existing_preview(directory):
    result = search_both(directory, "early-tag", False)
    assert result["matched_snippet"] == BODY[:200]
