"""Rigid transforms must not change the door evidence for template units (#1828)."""
from __future__ import annotations

import json
import math
import os
from pathlib import Path
import subprocess

import pytest

ezdxf = pytest.importorskip("ezdxf")

FIXTURE = Path(__file__).parent / "fixtures/takeoff_bench/02_fake_inches_metric_mm.dxf"


def _measure(path: Path, *options: str) -> dict:
    binary = os.environ.get("MAIYULAO_CAD_BIN") or os.environ.get("CAD_BIN")
    if not binary:
        binary = Path(__file__).parents[1] / "rust/cadpeek_rs/target/debug/maiyulao-cad"
    if not Path(binary).is_file():
        pytest.skip("Build the CLI or set MAIYULAO_CAD_BIN")
    return json.loads(subprocess.check_output(
        [binary, "measure", str(path), *options, "--json"], timeout=45,
    ))


@pytest.mark.parametrize(
    "angle,mirror",
    [(0, False), (5, False), (30, False), (45, False), (90, False), (180, False), (30, True)],
)
@pytest.mark.parametrize("header", [1, 4])
def test_rotating_a_metric_room_preserves_units_and_door(tmp_path: Path, angle, mirror, header):
    doc = ezdxf.readfile(FIXTURE)
    doc.header["$INSUNITS"] = header
    transform = ezdxf.math.Matrix44.chain(
        ezdxf.math.Matrix44.scale(-1 if mirror else 1, 1, 1),
        ezdxf.math.Matrix44.z_rotate(math.radians(angle)),
    )
    for entity in doc.modelspace():
        entity.transform(transform)
    path = tmp_path / "room.dxf"
    doc.saveas(path)

    result = _measure(path)
    source = "physical_sanity_fake_inches_to_mm" if header == 1 else "insunits"
    assert result["scale_source"] == source
    assert result["total_net_area_m2"] == pytest.approx(20.0)
    rooms = _measure(path, "--rooms")
    assert rooms["rooms_total_area_m2"] == pytest.approx(20.0)
    assert [door["clear_width_mm"] for door in rooms["door_openings"]] == pytest.approx([900.0])


@pytest.mark.parametrize(
    "radius,xscale,yscale,expected",
    [
        (450, 2, 2, 0.001),
        (450, -2, 2, 0.001),
        (36, 1, 1, 0.0254),
        (900, 1, 0.95, 0.0254),
        # A float32 round trip of a uniform scale is still a circle.
        (900, 1, 0.99999994, 0.001),
    ],
)
def test_insert_uses_the_placed_circle(tmp_path: Path, radius, xscale, yscale, expected):
    doc = ezdxf.readfile(FIXTURE)
    space = doc.modelspace()
    (arc,) = space.query("ARC")
    anchor = arc.dxf.center
    space.delete_entity(arc)
    block = doc.blocks.new("LEAF")
    block.add_arc((0, 0), radius, 0, 90)
    space.add_blockref("LEAF", anchor, dxfattribs={
        "rotation": 30, "xscale": xscale, "yscale": yscale,
    })
    path = tmp_path / "insert.dxf"
    doc.saveas(path)
    assert _measure(path)["meters_per_scaled_unit"] == pytest.approx(expected)


@pytest.mark.parametrize("radius,expected", [(549, 0.0254), (550, 0.001), (1350, 0.001), (1351, 0.0254)])
def test_quarter_turn_at_the_door_width_limits(tmp_path: Path, radius, expected):
    # At 89 degrees a radius reconstructed from the summed length can fall
    # just below 550, even though the stored circle is exactly on the limit.
    doc = ezdxf.readfile(FIXTURE)
    (arc,) = doc.modelspace().query("ARC")
    arc.dxf.radius = radius
    arc.dxf.start_angle = 89
    arc.dxf.end_angle = 179
    path = tmp_path / "width.dxf"
    doc.saveas(path)
    assert _measure(path)["meters_per_scaled_unit"] == pytest.approx(expected)
