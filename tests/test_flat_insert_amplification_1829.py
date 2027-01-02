"""Single-level INSERTs of a heavy block are not a nested-block bomb (#1829).

The file-size amplification guard used to charge every top-level INSERT with its
full expansion. A DWG stores an INSERT in ~50 bytes, so 900 inserts of a
100-entity block (~91.8k entities from ~55 KB) were refused as a "nested-block
bomb" while the same drawing as DXF opened, and `Drawing.save("*.dwg")` failed
its own readback. A genuinely nested heavy block must still be refused.
"""

import json
import os
import subprocess
from pathlib import Path

import pytest


def _binary():
    configured = os.environ.get("MAIYULAO_CAD_BIN")
    if configured:
        return str(Path(configured).resolve())
    target = Path(__file__).resolve().parents[1] / "rust" / "cadpeek_rs" / "target"
    for profile in ("debug", "release"):
        name = "maiyulao-cad.exe" if os.name == "nt" else "maiyulao-cad"
        native = target / profile / name
        if native.is_file():
            return str(native)
    pytest.skip("Build the CLI or set MAIYULAO_CAD_BIN")


def _run(binary, cwd, *args):
    env = dict(os.environ)
    env.pop("MAIYULAO_CAD_MAX_EXPANDED", None)
    return subprocess.run(
        [binary, *args], cwd=cwd, env=env, capture_output=True, text=True, timeout=120, check=False,
    )


_CAR = """
d.block("Car", (b) => {
  b.rect(-900, -2300, 1800, 4600);
  for (let i = 0; i < 99; i++) { const y = -2000 + i * 40; b.line(-800, y, 800, y + 15); }
});
"""

_LOT = """
const d = new cad.Drawing({ units: "mm" });
""" + _CAR + """
for (let r = 0; r < 30; r++) for (let c = 0; c < 30; c++) {
  const x = c * 2500, y = r * 6000;
  d.insert("Car", x + 1250, y + 2500);
  d.line(x, y, x, y + 5000);
}
return [d.save("lot.dxf").ok, d.save("lot.dwg").ok];
"""


def test_flat_heavy_block_dwg_saves_and_opens_like_its_dxf(tmp_path):
    binary = _binary()
    out = _run(binary, tmp_path, "eval", "--code", _LOT, "--json")
    payload = json.loads(out.stdout)
    assert out.returncode == 0 and payload.get("ok", True) is not False, out.stdout + out.stderr
    assert payload["result"] == [True, True]
    for name in ("lot.dxf", "lot.dwg"):
        q = _run(binary, tmp_path, "query", name, "--type", "INSERT", "--count-only", "--json")
        assert q.returncode == 0, f"{name}: {q.stdout}{q.stderr}"
        assert json.loads(q.stdout)["total"] == 900, name



def test_nested_heavy_block_is_still_refused(tmp_path):
    binary = _binary()
    # 30 x Row, each Row = 30 x Car (100 entities): multiplicative, ~91k from a small file.
    code = """
const d = new cad.Drawing({ units: "mm" });
""" + _CAR + """
d.block("Row", (b) => { for (let i = 0; i < 30; i++) b.insert("Car", i * 2500, 0); });
for (let r = 0; r < 30; r++) d.insert("Row", 0, r * 6000);
return d.save("nested.dxf").ok;
"""
    # Only the fixture is written with the guard off; it is opened under the default budget.
    out = subprocess.run(
        [binary, "eval", "--code", code, "--json"],
        cwd=tmp_path, env=dict(os.environ, MAIYULAO_CAD_MAX_EXPANDED="0"),
        capture_output=True, text=True, timeout=120, check=False,
    )
    assert out.returncode == 0, out.stdout + out.stderr
    q = _run(binary, tmp_path, "query", "nested.dxf", "--type", "INSERT", "--count-only", "--json")
    assert q.returncode != 0
    combined = q.stdout + q.stderr
    assert "ExpansionBudgetExceeded" in combined and "amplification" in combined, combined
