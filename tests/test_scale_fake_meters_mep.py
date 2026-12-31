"""End-to-end tests for fake $INSUNITS=Meters detection on mm MEP/HVAC drawings."""
from __future__ import annotations

import json
import os
from pathlib import Path
import subprocess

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


def _run_measure(path: Path) -> dict:
    raw = subprocess.check_output(
        [_cli_bin(), "measure", str(path), "--json"],
        timeout=45,
    )
    return json.loads(raw)


def _add_dim(
    msp,
    p1: tuple[float, float],
    p2: tuple[float, float],
    base: tuple[float, float],
    *,
    angle: float = 0.0,
) -> None:
    dim = msp.add_linear_dim(base=base, p1=p1, p2=p2, angle=angle, text="<>")
    dim.render()


def test_fake_meters_mm_mep_drawing_recovers_millimeters(tmp_path: Path) -> None:
    """A mm HVAC drawing mis-tagged as $INSUNITS=6 (Meters) with dense small elbow arcs."""
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 6  # Erroneous Meters header on a mm drawing
    msp = doc.modelspace()

    # 4000mm x 5000mm room -> true net area is 20.0 m² (NOT 20,000,000 m²)
    msp.add_lwpolyline([(0, 0), (4000, 0), (4000, 5000), (0, 5000)], close=True)
    msp.add_text("空调机房", dxfattribs={"height": 250, "insert": (1200, 2400)})

    # Associative dimensions in mm-scale range
    _add_dim(msp, (0, 0), (4000, 0), (2000, -800), angle=0.0)
    _add_dim(msp, (0, 5000), (4000, 5000), (2000, 5800), angle=0.0)
    _add_dim(msp, (0, 0), (0, 5000), (-800, 2500), angle=90.0)
    _add_dim(msp, (4000, 0), (4000, 5000), (4800, 2500), angle=90.0)

    # 20 small 90-degree duct/pipe elbow arcs (r=120mm) that outnumber real doors
    for i in range(20):
        cx = 6000.0 + (i % 5) * 400.0
        cy = 500.0 + (i // 5) * 400.0
        msp.add_arc((cx, cy), radius=120.0, start_angle=0.0, end_angle=90.0)

    # 4 genuine door-swing 90-degree arcs (r=900mm)
    for i in range(4):
        msp.add_arc((6000.0 + i * 1500.0, 3500.0), radius=900.0, start_angle=0.0, end_angle=90.0)

    dxf = tmp_path / "fake_meters_mep_mm.dxf"
    doc.saveas(dxf)

    res = _run_measure(dxf)
    assert res["ok"] is True
    assert res["meters_per_scaled_unit"] == pytest.approx(0.001, rel=1e-6)
    assert res["scale_source"] == "physical_sanity_fake_meters_to_mm"
    assert res["total_net_area_m2"] == pytest.approx(20.0, rel=0.02)


def test_genuine_meters_drawing_is_not_overridden(tmp_path: Path) -> None:
    """A genuine $INSUNITS=6 (Meters) architectural plan must stay at 1.0 m/CAD."""
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 6
    msp = doc.modelspace()

    # 4m x 5m room -> 20.0 m²
    msp.add_lwpolyline([(0, 0), (4, 0), (4, 5), (0, 5)], close=True)
    msp.add_text("办公室", dxfattribs={"height": 0.25, "insert": (1.2, 2.4)})

    _add_dim(msp, (0, 0), (4, 0), (2, -0.8), angle=0.0)
    _add_dim(msp, (0, 5), (4, 5), (2, 5.8), angle=0.0)
    _add_dim(msp, (0, 0), (0, 5), (-0.8, 2.5), angle=90.0)

    # 4 genuine 0.9m door-swing arcs
    for i in range(4):
        msp.add_arc((6.0 + i * 1.5, 2.0), radius=0.9, start_angle=0.0, end_angle=90.0)

    dxf = tmp_path / "genuine_meters_plan.dxf"
    doc.saveas(dxf)

    res = _run_measure(dxf)
    assert res["ok"] is True
    assert res["meters_per_scaled_unit"] == pytest.approx(1.0, rel=1e-6)
    assert res["scale_source"] == "insunits"
    assert res["total_net_area_m2"] == pytest.approx(20.0, rel=0.02)
