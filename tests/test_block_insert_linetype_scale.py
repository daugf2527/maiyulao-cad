"""A block's INSERT scale scales its linetype dashes like its geometry (#1815).

AutoCAD generates a block member's dashes in block coordinates and transforms the block as a
whole, so a DASH10 line (10 on, 5 off) inside a block inserted at 10x draws 100 on, 50 off:
the same dash array as a model-space line with linetype scale 10, not the 1x model pattern.

A non-uniform INSERT is only approximated: AutoCAD stretches each member's dashes by the scale
along that member's direction (a horizontal line in a block inserted at (4, 6) dashes at 4x),
while the renderer carries one scale per style. The tests pin the uniform case exactly, keep the
non-uniform one between the axis scales, and record AutoCAD's directional result as an expected
failure so a faithful fix is not blocked by them.
"""

import os
import re
import subprocess
from pathlib import Path

import pytest

ezdxf = pytest.importorskip("ezdxf")

REPO = Path(__file__).resolve().parents[1]
DASH_RE = re.compile(r'<path [^>]*stroke="(#[0-9a-fA-F]{6})"[^>]*stroke-dasharray="([^"]+)"')


def cad_bin() -> str:
    env_bin = os.environ.get("MAIYULAO_CAD_BIN")
    if env_bin:
        return env_bin
    binary = REPO / "rust/cadpeek_rs/target/debug/maiyulao-cad"
    if not binary.is_file():
        pytest.skip("Build the CLI or set MAIYULAO_CAD_BIN")
    return str(binary)


def render_dashes(
    tmp_path: Path, xscale: float, yscale: float, ltscale: float = 1.0
) -> dict[str, list[float]]:
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4
    doc.header["$LTSCALE"] = 1.0
    doc.linetypes.add("DASH10", pattern=[15.0, 10.0, -5.0], description="__ __ __")
    msp = doc.modelspace()
    # Red: the 1x model-space pattern. Magenta: a model-space line scaled like the block.
    # Colors are picked to clear the light-theme 3:1 stroke contrast untouched (ACI 3 green
    # would be darkened to #00ad00), so the SVG stroke identifies each line.
    msp.add_line((0, 0), (300, 0), dxfattribs={"linetype": "DASH10", "color": 1})
    msp.add_line(
        (0, 100), (300, 100), dxfattribs={"linetype": "DASH10", "color": 6, "ltscale": ltscale}
    )
    blk = doc.blocks.new("DASHBLK")
    blk.add_line((0, 0), (30, 0), dxfattribs={"linetype": "DASH10", "color": 5})
    msp.add_blockref("DASHBLK", (0, 50), dxfattribs={"xscale": xscale, "yscale": yscale})
    dxf = tmp_path / "block_scaled_linetype.dxf"
    svg = tmp_path / "out.svg"
    doc.saveas(dxf)
    subprocess.run(
        [cad_bin(), "render", str(dxf), "-o", str(svg), "--max-px", "1200", "--json"],
        check=True,
        capture_output=True,
        timeout=60,
    )
    text = svg.read_text(encoding="utf-8")
    return {
        m.group(1).lower(): [float(v) for v in m.group(2).split(",")]
        for m in DASH_RE.finditer(text)
    }


def block_and_model(dashes: dict[str, list[float]]) -> tuple[list[float], list[float]]:
    model, block = dashes.get("#ff0000"), dashes.get("#0000ff")
    assert model and block, dashes
    return block, model


def test_block_dashes_follow_a_uniform_insert_scale(tmp_path):
    dashes = render_dashes(tmp_path, 10.0, 10.0, ltscale=10.0)
    block, model = block_and_model(dashes)
    scaled = dashes.get("#ff00ff")
    assert scaled, dashes
    assert block == pytest.approx(scaled, rel=0.02), dashes
    assert block[0] / model[0] == pytest.approx(10.0, rel=0.02), dashes


def test_non_uniform_insert_scale_stays_between_the_axis_scales(tmp_path):
    block, model = block_and_model(render_dashes(tmp_path, 4.0, 6.0))
    assert 4.0 * 0.98 <= block[0] / model[0] <= 6.0 * 1.02, (block, model)


@pytest.mark.xfail(
    reason="directional dash stretch under a non-uniform INSERT is not modelled yet (#1815 review)",
    strict=False,
)
def test_non_uniform_insert_stretches_dashes_along_the_member(tmp_path):
    # AutoCAD: the block's horizontal line is stretched by the X scale alone.
    block, model = block_and_model(render_dashes(tmp_path, 4.0, 6.0))
    assert block[0] / model[0] == pytest.approx(4.0, rel=0.02), (block, model)
