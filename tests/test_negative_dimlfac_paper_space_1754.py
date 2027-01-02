"""Issue #1754: a negative DIMLFAC is AutoCAD's paper-space viewport convention.

On a sheet it applies as its magnitude (a 50 mm line on a 1:100 viewport, ``DIMLFAC = -100``,
reads ``5000``); on Model it is ignored and the dimension shows the plain measurement. A
linear dimension never shows a negative length. ``query``, ``audit`` and ``render`` must agree
for a block-less dimension (no cached ``*D`` block), so the renderer synthesizes its text.
"""
from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parents[1]


def _cli_bin() -> str:
    for key in ("MAIYULAO_CAD_BIN", "CAD_BIN", "CADPEEK_CLI_BIN"):
        val = os.environ.get(key)
        if val and Path(val).is_file():
            return val
    dbg = REPO / "rust/cadpeek_rs/target/debug/maiyulao-cad"
    if not dbg.is_file():
        pytest.skip("Build the CLI or set MAIYULAO_CAD_BIN")
    return str(dbg)


def _run(cwd: Path, *args: object) -> dict:
    cp = subprocess.run(
        [_cli_bin(), *map(str, args)], cwd=cwd, capture_output=True, text=True, timeout=60, check=False
    )
    assert cp.returncode == 0, f"CLI failed args={args}\nstdout={cp.stdout}\nstderr={cp.stderr}"
    return json.loads(cp.stdout)


def _dimension(handle: str, space: int, y: float, text: str) -> str:
    return (
        f"  0\nDIMENSION\n  5\n{handle}\n 67\n{space}\n  8\n0\n  3\nPS_NEG\n"
        f" 10\n50.0\n 20\n{y}\n 30\n0.0\n 11\n25.0\n 21\n{y}\n 31\n0.0\n 70\n32\n  1\n{text}\n"
        " 13\n0.0\n 23\n0.0\n 33\n0.0\n 14\n50.0\n 24\n0.0\n 34\n0.0\n 50\n0.0\n"
    )


def _drawing(tmp_path: Path, paper: bool) -> Path:
    space = 1 if paper else 0
    # Handle 22 states the real model length by hand; it only makes sense on the sheet.
    manual = _dimension("22", space, 30.0, "5000") if paper else ""
    dxf = (
        "  0\nSECTION\n  2\nHEADER\n  9\n$ACADVER\n  1\nAC1024\n  9\n$INSUNITS\n 70\n4\n"
        f"  9\n$TILEMODE\n 70\n{0 if paper else 1}\n  0\nENDSEC\n"
        "  0\nSECTION\n  2\nTABLES\n  0\nTABLE\n  2\nDIMSTYLE\n  5\n10\n 70\n1\n"
        "  0\nDIMSTYLE\n105\n11\n  2\nPS_NEG\n 70\n0\n140\n2.5\n144\n-100.0\n  0\nENDTAB\n  0\nENDSEC\n"
        "  0\nSECTION\n  2\nENTITIES\n"
        f"  0\nLINE\n  5\n20\n 67\n{space}\n  8\n0\n 10\n0.0\n 20\n0.0\n 30\n0.0\n 11\n50.0\n 21\n0.0\n 31\n0.0\n"
        + _dimension("21", space, 15.0, "")
        + manual
        + "  0\nENDSEC\n  0\nEOF\n"
    )
    path = tmp_path / ("ps.dxf" if paper else "ms.dxf")
    path.write_text(dxf, encoding="utf-8")
    return path


def _number(text: str) -> float:
    return float(text.replace(",", ""))


@pytest.mark.parametrize(("paper", "layout", "expected"), [(True, "Layout1", 5000.0), (False, "Model", 50.0)])
def test_query_and_render_read_negative_dimlfac_for_the_space(tmp_path, paper, layout, expected):
    path = _drawing(tmp_path, paper)
    rows = _run(tmp_path, "query", path.name, "--layout", layout, "--type", "DIMENSION", "--json")["entities"]
    shown = {r["handle_hex"]: r["text"] for r in rows}
    assert _number(shown["21"]) == expected, shown

    labels_path = tmp_path / f"{layout}_labels.json"
    _run(tmp_path, "render", path.name, "--layout", layout, "-o", f"{layout}.png",
         "--labels-json", labels_path.name, "--json")
    labels = [lbl["text"] for lbl in json.loads(labels_path.read_text(encoding="utf-8"))["labels"]]
    assert labels, "the block-less dimension must draw its text"
    assert not any(t.strip().startswith("-") for t in labels), labels
    numbers = [_number(t) for t in labels]
    # On the sheet handle 22 draws its manual "5000" next to handle 21's computed value.
    assert numbers == [expected] * (2 if paper else 1), labels


def test_audit_accepts_the_manual_model_length_on_the_sheet(tmp_path):
    path = _drawing(tmp_path, paper=True)
    anomalies = _run(tmp_path, "audit", path.name, "--layout", "Layout1", "--json")["dim_anomalies"]
    wrong = [a for a in anomalies if a.get("handle") == "22" and a.get("kind") == "manual_override_mismatch"]
    assert not wrong, anomalies
