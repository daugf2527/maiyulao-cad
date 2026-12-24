"""Verify legacy and current consumers receive identical UTF-8 CSV files."""

import codecs
import csv
import io
import json
import os
import shutil
import subprocess
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
SAMPLE = ROOT / "tests/fixtures/public_dwgs/sample_AC1018.dwg"


def _cli():
    target = ROOT / "rust/cadpeek_rs/target"
    return os.environ.get("MAIYULAO_CAD_BIN") or next(
        target / profile / "maiyulao-cad"
        for profile in ("debug", "release")
        if (target / profile / "maiyulao-cad").is_file()
    )


def _csv_bytes(rows, newline):
    result = io.StringIO(newline="")
    writer = csv.writer(result, lineterminator=newline)
    writer.writerows(rows)
    return result.getvalue().encode("utf-8-sig")


def _stats(path, binary):
    result = subprocess.run(
        [binary, "measure", SAMPLE, "--json", "--csv-dir", path / "measure"],
        capture_output=True, check=True, timeout=30,
    )
    stats = json.loads(result.stdout)
    for name in ("stats", "measure"):
        subprocess.run(
            [binary, name, SAMPLE, "--csv-dir", path / (name + "-text")],
            capture_output=True, check=True, timeout=30,
        )
    calls = [
        {"jsonrpc": "2.0", "method": "tools/call", "id": i,
         "params": {"name": name, "arguments": {"file": str(SAMPLE), "csv_dir": str(path / name)}}}
        for i, name in enumerate(("cad_measure", "cad_stats"))
    ]
    result = subprocess.run(
        [binary, "mcp", "--workspace", str(path)], input=b"".join(json.dumps(c).encode() + b"\n" for c in calls),
        capture_output=True, check=True, timeout=30,
    )
    frames = [json.loads(line) for line in result.stdout.splitlines()]
    assert sorted(frame["id"] for frame in frames) == [0, 1]
    assert all(not frame["result"]["isError"] for frame in frames)
    blocks = [["block", "count", "dynamic_count", "layers"]]
    layers = [["layer", "entity_count", "total_length", "closed_area"]]
    for row in stats["by_block"]:
        blocks.append([row["block"], row["count"], row["dynamic_count"], ";".join(row["layers"])])
    for row in stats["by_layer"]:
        layers.append([row["layer"], row["entity_count"], f'{row["total_length"]:.3f}',
                       "" if row["closed_area"] is None else f'{row["closed_area"]:.3f}'])
    assert len(layers) > 1 and len(blocks) > 1
    for tab, rows in [("blocks.csv", blocks), ("layers.csv", layers)]:
        for invocation in ("measure", "measure-text", "stats-text", "cad_measure", "cad_stats"):
            assert (path / invocation / tab).read_bytes() == _csv_bytes(rows, "\n")


def _catalog(path, binary):
    source = path / "drawings"
    source.mkdir(parents=True)
    name = '第1页,"泵"\r\nB.dwg' if os.name == "posix" else "第1页,泵.dwg"
    shutil.copyfile(SAMPLE, source / name)
    out = path / "catalog"
    subprocess.run(
        [binary, "inspect", source, "-o", out, "--json"],
        capture_output=True, check=True, timeout=30,
    )
    body = (out / "catalog_summary.csv").read_bytes()
    assert body.startswith(codecs.BOM_UTF8)
    records = list(csv.reader(io.StringIO(body.decode("utf-8-sig"), newline="")))
    assert len(records) == 2 and all(len(row) == 15 for row in records)
    assert records[1][1:3] == [name.replace("\r\n", " ")] * 2
    assert body == _csv_bytes(records, "\r\n")


def test_csv_exports(tmp_path):
    _stats(tmp_path, _cli())
    _catalog(tmp_path, _cli())


def test_bad_second_target_preserves_first_table(tmp_path):
    existing = tmp_path / "blocks.csv"
    existing.write_bytes(b"previous blocks")
    (tmp_path / "layers.csv").mkdir()
    result = subprocess.run(
        [_cli(), "measure", SAMPLE, "--json", "--csv-dir", tmp_path],
        capture_output=True, timeout=30,
    )
    assert result.returncode != 0
    assert b"layers.csv" in result.stderr + result.stdout
    assert existing.read_bytes() == b"previous blocks"
    assert sorted(path.name for path in tmp_path.iterdir()) == ["blocks.csv", "layers.csv"]


def test_stats_csv_requires_full_statistics_for_one_layout(tmp_path):
    """JSON/statistics projections must not claim success while silently dropping CSV output."""
    import ezdxf

    drawing = tmp_path / "two-layouts.dxf"
    doc = ezdxf.new("R2018", units=4)
    block = doc.blocks.new("Valve")
    block.add_line((0, 0), (1, 0))
    model = doc.modelspace()
    model.add_lwpolyline([(0, 0), (10, 0), (10, 10), (0, 10)], close=True)
    for layout in (model, doc.layout("Layout1")):
        layout.add_blockref("Valve", (2, 2))
    doc.layout("Layout1").add_lwpolyline([(0, 0), (12, 0), (12, 10), (0, 10)], close=True)
    doc.saveas(drawing)

    bin_path = _cli()
    reason = "requires full statistics for one layout"
    # Run every case before asserting, so a baseline failure shows all routes that lost CSVs.
    cli_cases = [
        ("measure", "aLl", ("--json",), False),
        ("measure", "all", (), False),
        ("measure", "Model", ("--instances", "--json"), False),
        ("measure", "Model", ("--loops", "--json"), False),
        ("stats", "Model", ("--instances", "--json"), False),
        ("measure", "Model", ("--json",), True),
        ("stats", "Layout1", (), True),
        ("measure", "auto", ("--json",), True),
    ]
    failed = []
    for i, (verb, layout, options, supported) in enumerate(cli_cases):
        out = tmp_path / f"cli-{i}"
        result = subprocess.run(
            [bin_path, verb, drawing, "--layout", layout, "--no-rotate", "--csv-dir", out, *options],
            capture_output=True, timeout=30, text=True,
        )
        if supported:
            assert result.returncode == 0, (options, result.stdout, result.stderr)
            assert (out / "blocks.csv").read_bytes().startswith(codecs.BOM_UTF8)
            assert (out / "layers.csv").read_bytes().startswith(codecs.BOM_UTF8)
        elif result.returncode == 0 or reason not in result.stdout + result.stderr or out.exists():
            failed.append((verb, layout, options, result.returncode, out.exists()))
    ordinary = subprocess.run(
        [bin_path, "measure", drawing, "--layout", "all", "--json"],
        capture_output=True, check=True, timeout=30,
    )
    assert {row["active_layout"] for row in json.loads(ordinary.stdout)["layouts_data"]} == {
        "Model", "Layout1",
    }

    mcp_cases = [
        ("cad_measure", {"layout": "ALL"}, False),
        ("cad_stats", {"layout": "all"}, False),
        ("cad_measure", {"layout": "Model", "loops": True}, False),
        ("cad_measure", {"layout": "Model", "instances": True}, False),
        ("cad_stats", {"layout": "Model", "instances": True}, False),
        ("cad_measure", {"layout": "Model"}, True),
        ("cad_stats", {"layout": "Layout1"}, True),
        ("cad_stats", {"layout": "auto"}, True),
    ]
    calls = [
        {"jsonrpc": "2.0", "method": "tools/call", "id": i,
         "params": {"name": name, "arguments": {
             "file": str(drawing), "csv_dir": str(tmp_path / f"mcp-{i}"), **arguments,
         }}}
        for i, (name, arguments, _) in enumerate(mcp_cases)
    ]
    ordinary_index = len(calls)
    calls.append({"jsonrpc": "2.0", "method": "tools/call", "id": ordinary_index,
                  "params": {"name": "cad_stats", "arguments": {
                      "file": str(drawing), "layout": "all",
                  }}})
    result = subprocess.run(
        [bin_path, "mcp", "--workspace", str(tmp_path)],
        input="".join(json.dumps(call) + "\n" for call in calls),
        capture_output=True, check=True, timeout=30, text=True,
    )
    replies = {frame["id"]: frame["result"] for frame in map(json.loads, result.stdout.splitlines())}
    assert sorted(replies) == list(range(len(calls)))
    for i, (tool, arguments, supported) in enumerate(mcp_cases):
        out = tmp_path / f"mcp-{i}"
        reply = replies[i]
        if supported:
            assert not reply["isError"], (tool, arguments, reply)
            assert (out / "blocks.csv").read_bytes().startswith(codecs.BOM_UTF8)
            assert (out / "layers.csv").read_bytes().startswith(codecs.BOM_UTF8)
        elif not reply["isError"] or reason not in reply["content"][0]["text"] or out.exists():
            failed.append((tool, arguments, reply["isError"], out.exists()))
    ordinary_reply = replies[ordinary_index]
    assert not ordinary_reply["isError"]
    assert {
        row["active_layout"]
        for row in json.loads(ordinary_reply["content"][0]["text"])["layouts_data"]
    } == {"Model", "Layout1"}
    assert not failed, failed
