"""Render warnings follow proven style dependencies without trimming font inventories."""

import json
import subprocess
from pathlib import Path

import ezdxf
import pytest
from common import cad_bin


def _cli(*args):
    return json.loads(subprocess.check_output([cad_bin(), *args, "--json"], timeout=60))


@pytest.mark.parametrize("ext", ["png", "pdf", "svg"])
def test_render_omits_unused_shx_and_keeps_block_font(tmp_path: Path, ext: str):
    doc = ezdxf.new("R2013")
    font = "unused_render_label_2bdd.shx"
    doc.styles.add("Label", font=font)
    doc.modelspace().add_line((0, 0), (100, 100))

    def warnings(name):
        path = tmp_path / f"{name}.dxf"
        doc.saveas(path)
        assert font in _cli("query", path)["missing_shx_fonts"]
        out = _cli("render", path, "-o", tmp_path / f"{name}.{ext}")
        return [s for s in out.get("degraded_reasons", []) if s.startswith("missing_shx_fonts(")]

    assert not warnings("geometry")
    doc.styles.add("Visible", font="Arial.ttf")
    doc.modelspace().add_text("visible", dxfattribs={"style": "Visible"})
    assert not warnings("direct")
    block = doc.blocks.new("Tag")
    block.add_text("tag", dxfattribs={"style": "Label"})
    doc.modelspace().add_blockref("Tag", (20, 20))
    assert warnings("block") == ["missing_shx_fonts(1)"]
