"""Agent-facing error discoverability (#258, #259): bad arguments must fail loudly and point at the fix.

Found by the #244 agent A/B evaluation: models silently got zero rows for a misspelled entity type and
could not tell which object a create spec was missing a field on.
"""

from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
CLI = os.environ.get("CAD_BIN", ROOT / "rust/cadpeek_rs/target/debug/maiyulao-cad")
FIXTURE = ROOT / "tests" / "fixtures" / "torture_master.dxf"


def _run(*args: str, stdin: str | None = None) -> tuple[int, dict]:
    cp = subprocess.run([str(CLI), *args, "--json"], input=stdin, capture_output=True, text=True, timeout=120)
    return cp.returncode, json.loads(cp.stdout)


@pytest.mark.parametrize("bad,guess", [("NOPE_TYPE", None), ("TXT", "TEXT"), ("LWPOLYLIN", "LWPOLYLINE")])
def test_unknown_entity_type_is_invalid_args(bad, guess):
    rc, out = _run("query", str(FIXTURE), "--type", bad)
    assert rc == 2 and out["ok"] is False and out["error_code"] == "INVALID_ARGS"
    assert f"'{bad}'" in out["message"] and "ANY_TEXT" in out["message"]
    if guess:
        assert f"did you mean '{guess}'" in out["message"]
    assert "mutually exclusive" not in out["hint"]


def test_known_types_still_work_even_when_absent():
    rc, out = _run("query", str(FIXTURE), "--type", "TEXT,ANY_TEXT,3DSOLID")
    assert rc == 0 and out["ok"] is True and out["total"] > 0
    rc, out = _run("query", str(FIXTURE), "--type", "3DSOLID")
    assert rc == 0 and out["total"] == 0


def test_layer_color_defaults_and_missing_field_names_the_element(tmp_path):
    spec = {"units": "mm", "layers": [{"name": "A"}], "entities": [{"type": "line", "from": [0, 0], "to": [1, 0], "layer": "A"}]}
    rc, out = _run("annotate", "--create", "-", "-o", str(tmp_path / "ok.dxf"), stdin=json.dumps(spec))
    assert rc == 0 and out["ok"] is True  # color is optional now (defaults to 7)

    spec["layers"] = [{"name": "A"}, {"color": 3}]
    rc, out = _run("annotate", "--create", "-", "-o", str(tmp_path / "bad.dxf"), stdin=json.dumps(spec))
    assert rc == 2 and out["error_code"] == "INVALID_ARGS"
    assert "layers[1]: missing field `name`" in out["message"]
    assert "annotate --help" in out["message"] and "eval --dts" in out["message"]
    assert not (tmp_path / "bad.dxf").exists()
