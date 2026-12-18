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
                       f'{row["closed_area"]:.3f}'])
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
