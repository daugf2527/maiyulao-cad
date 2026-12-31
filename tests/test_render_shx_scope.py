"""Query and render report the same direct and indirect SHX dependencies as inspect."""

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
        expected = [font] if name == "block" else []
        assert _cli("inspect", path)["inspect"]["missing_shx_fonts"] == expected
        query = _cli("query", path)
        assert query["missing_shx_fonts"] == expected
        questions = (query.get("elicitation") or {}).get("questions", [])
        asks_for_assets = any(q["id"] == "missing_assets_or_encoding" for q in questions)
        assert asks_for_assets == bool(expected)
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


@pytest.mark.parametrize("kind", ["text", "attrib", "dimension", "linetype"])
def test_render_keeps_referenced_shx(tmp_path: Path, kind: str):
    doc = ezdxf.new("R2013")
    doc.styles.add("Label", font="missing_indirect_label_2bdd.shx")
    model = doc.modelspace()
    line = model.add_line((0, 0), (100, 100))
    if kind == "text":
        model.add_text("tag", dxfattribs={"style": "Label"})
    elif kind == "attrib":
        doc.blocks.new("Tag").add_line((0, 0), (1, 1))
        ref = model.add_blockref("Tag", (20, 20))
        ref.add_attrib("NAME", "tag", dxfattribs={"style": "Label"})
    elif kind == "dimension":
        doc.dimstyles.new("Indirect", dxfattribs={"dimtxsty": "Label"})
        model.add_linear_dim(base=(0, 1), p1=(0, 0), p2=(5, 0), dimstyle="Indirect")
    else:
        doc.linetypes.add("TextLine", pattern='A,0.5,-0.2,["TAG",Label,S=0.1],-0.2', length=0.9)
        line.dxf.linetype = "TextLine"
    path = tmp_path / f"{kind}.dxf"
    doc.saveas(path)
    out = _cli("render", path, "-o", path.with_suffix(".png"))
    assert "missing_shx_fonts(1)" in out["degraded_reasons"]
