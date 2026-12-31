"""#1312: a measure that calibrated a $INSUNITS=0 drawing must not ask for its base unit.

`01_dimlfac10_unitless.dxf` is unitless, but DIMLFAC=10 corroborated by its "24.0m²" area label
calibrates it to 0.01 m per CAD unit. Asking `base_unit` there claims "no calibrated dimensions"
and recommends a unit (inch) that, once applied, inflates the 24 m² room 6.45x. A truly
uncalibrated unitless sheet (`06_nts_uncalibrated_trap.dxf`) must still be asked.
"""

import json
import os
from pathlib import Path
import subprocess

import pytest


ROOT = Path(__file__).resolve().parents[1]
BIN = Path(
    os.environ.get("MAIYULAO_CAD_BIN")
    or os.environ.get("CAD_BIN")
    or ROOT / "rust/cadpeek_rs/target/release/maiyulao-cad"
).resolve()
BENCH = ROOT / "tests/fixtures/takeoff_bench"
CALIBRATED = BENCH / "01_dimlfac10_unitless.dxf"
UNCALIBRATED = BENCH / "06_nts_uncalibrated_trap.dxf"

pytestmark = pytest.mark.skipif(not BIN.is_file(), reason="maiyulao-cad binary not built")


def measure(path, *args):
    proc = subprocess.run(
        [str(BIN), "measure", str(path), "--json", *args],
        capture_output=True,
        text=True,
        timeout=60,
        cwd=path.parent,
    )
    return json.loads(proc.stdout)


# Every measure entry that resolves a scale must feed it to the base_unit question.
MODES = [
    (),
    ("--loops",),
    ("--rooms",),
    ("--only", "lengths"),
    ("--symbols",),
    ("--layout", "all"),
]


def question_ids(out):
    return [q["id"] for q in (out.get("elicitation") or {}).get("questions", [])]


@pytest.mark.parametrize("mode", MODES)
def test_calibrated_unitless_drawing_is_not_asked_for_base_unit(mode):
    out = measure(CALIBRATED, *mode)
    assert "base_unit" not in question_ids(out), out.get("elicitation")


def test_calibrated_unitless_area_stays_verified():
    out = measure(CALIBRATED)
    assert out["meters_per_scaled_unit"] == pytest.approx(0.01, rel=1e-12)
    assert out["scale_source"] == "dimlfac×area_label_corroborated"
    assert out["total_net_area_m2"] == pytest.approx(24.0, rel=1e-9)


@pytest.mark.parametrize("mode", MODES)
def test_uncalibrated_unitless_drawing_is_still_asked_for_base_unit(mode):
    out = measure(UNCALIBRATED, *mode)
    assert "base_unit" in question_ids(out), out.get("elicitation")
