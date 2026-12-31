"""Verify the standalone CLI exits cleanly on BrokenPipe instead of panicking."""
from __future__ import annotations

import os
from pathlib import Path
import subprocess
import sys

import pytest

ezdxf = pytest.importorskip("ezdxf")


def _cli_bin() -> str:
    binary = os.environ.get("MAIYULAO_CAD_BIN") or os.environ.get("CAD_BIN")
    if binary and Path(binary).is_file():
        return binary
    fallback = Path(__file__).parents[1] / "rust/cadpeek_rs/target/debug/maiyulao-cad"
    if fallback.is_file():
        return str(fallback)
    pytest.skip("Build the CLI or set MAIYULAO_CAD_BIN")


def _make_dense_dxf(path: Path, count: int = 1200) -> Path:
    doc = ezdxf.new("R2010", units=4)
    msp = doc.modelspace()
    for i in range(count):
        y = float(i * 100)
        msp.add_line((0.0, y), (1000.0, y))
    doc.saveas(path)
    return path


@pytest.mark.skipif(sys.platform == "win32", reason="POSIX pipe EPIPE semantics")
@pytest.mark.parametrize(
    "extra_args",
    [
        ["--limit", "1200", "--json"],
        ["--limit", "1200"],
    ],
    ids=["json", "text"],
)
def test_cli_exits_cleanly_on_broken_pipe(tmp_path: Path, extra_args: list[str]) -> None:
    binary = _cli_bin()
    dxf = _make_dense_dxf(tmp_path / "dense_lines.dxf")
    proc = subprocess.Popen(
        [binary, "query", str(dxf), *extra_args],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    assert proc.stdout is not None
    assert proc.stderr is not None
    head = proc.stdout.read(64)
    assert head, "expected CLI to emit output before pipe closure"
    proc.stdout.close()
    stderr = proc.stderr.read().decode("utf-8", errors="replace")
    rc = proc.wait(timeout=30)
    assert "panicked" not in stderr, f"CLI panicked on broken pipe:\n{stderr}"
    assert "Broken pipe" not in stderr, f"CLI reported Broken pipe error:\n{stderr}"
    assert rc == 0, f"expected clean exit 0 on broken pipe, got {rc}; stderr:\n{stderr}"
