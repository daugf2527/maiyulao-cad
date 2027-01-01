"""The Python entry point must preserve the same opt-in spec report as the CLI."""

import json
import os
import subprocess

import pytest


def test_python_spec_audit_is_opt_in_and_matches_cli(tmp_path):
    cadpeek = pytest.importorskip("cadpeek")
    cli = os.environ.get("MAIYULAO_CAD_BIN") or os.environ.get("CAD_BIN")
    if not cli:
        pytest.skip("CLI required for parity check")
    drawing = tmp_path / "invalid.dxf"
    drawing.write_text(
        "0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1032\n0\nENDSEC\n"
        "0\nSECTION\n2\nENTITIES\n"
        "0\nMTEXT\n5\n10\n8\n0\n10\n0.0\n20\n0.0\n30\n0.0\n40\n5.0\n44\n9.0\n1\nBAD\n"
        "0\nENDSEC\n0\nEOF\n",
        encoding="ascii",
    )
    report = json.loads(subprocess.check_output(
        [cli, "audit", str(drawing), "--spec", "--json"], timeout=30
    ))["spec_audit"]
    assert report["error_count"] >= 1
    assert "spec_audit" not in cadpeek.audit(drawing)
    assert cadpeek.audit(drawing, spec=True)["spec_audit"] == report
    assert "spec_audit" not in cadpeek.audit(drawing, spec=False)
