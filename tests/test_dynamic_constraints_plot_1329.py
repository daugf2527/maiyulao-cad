"""#1329: dimensional constraints (*LayerNameForDynamicConstraint / *ADSK_CONSTRAINTS) never plot.

AutoCAD shows dynamic constraints on screen only; they "are not outputted to a device" and do not
display when the drawing is plotted. Default (plot-semantics) render, PDF, SVG and --labels-json
must therefore drop them, and they must not stretch render / inspect auto-framing. They stay
inspectable through query.
"""

import json
import os
import re
import subprocess
from pathlib import Path

import ezdxf
import pytest

REPO = Path(__file__).resolve().parents[1]
PUBLIC = REPO / "tests/fixtures/public_dwgs"
MECH = PUBLIC / "mechanical_example-imperial.dwg"
ARCH = PUBLIC / "architectural_example-imperial.dwg"
# Whole-name, case-insensitive, untrimmed, like `cad_kernel::is_dynamic_constraint_layer`.
CONSTRAINT_LAYER = re.compile(
    r"\*(?:layernamefordynamicconstraint|adsk_constraints(?:_[0-9]+)?)", re.ASCII | re.IGNORECASE
)


def cad_bin() -> str:
    env_bin = os.environ.get("MAIYULAO_CAD_BIN") or os.environ.get("CAD_BIN")
    if env_bin:
        return env_bin
    root = REPO / "rust/cadpeek_rs/target"
    return str(max(root.glob("*/maiyulao-cad"), key=lambda p: p.stat().st_mtime_ns))


def cli_json(*args):
    proc = subprocess.run([cad_bin(), *args], capture_output=True, text=True, timeout=120)
    assert proc.returncode == 0, proc.stderr[-1200:]
    return json.loads(proc.stdout)


def is_constraint_layer(name) -> bool:
    return CONSTRAINT_LAYER.fullmatch(str(name or "")) is not None


def test_constraint_layer_match_is_whole_name_1329():
    for name in ("*LayerNameForDynamicConstraint", "*ADSK_CONSTRAINTS", "*adsk_constraints_12"):
        assert is_constraint_layer(name), name
    for name in ("*ADSK_CONSTRAINTSX", "*ADSK_CONSTRAINTS_", "*ADSK_CONSTRAINTS_OLD", "*ADSK_CONSTRAINTS_1A",
                 "*LayerNameForDynamicConstraint2", " *ADSK_CONSTRAINTS", "*ADSK_CONSTRAINTS ",
                 "XREF|*ADSK_CONSTRAINTS", "ADSK_CONSTRAINTS", "*ADS\u212a_CONSTRAINTS", "", None):
        assert not is_constraint_layer(name), name


def render_with_labels(path: Path, tmp_path: Path):
    labels_path = tmp_path / f"{path.stem}.labels.json"
    res = cli_json("render", str(path), "-o", str(tmp_path / f"{path.stem}.png"),
                   "--labels-json", str(labels_path), "--json")
    return res, json.loads(labels_path.read_text(encoding="utf-8"))["labels"]


def inspect_bbox(path: Path):
    b = cli_json("inspect", str(path), "--json")["inspect"]["bbox"]
    return [b["xmin"], b["ymin"], b["xmax"], b["ymax"]]


def union(boxes):
    return [min(b[0] for b in boxes), min(b[1] for b in boxes),
            max(b[2] for b in boxes), max(b[3] for b in boxes)]


def model_entities(path: Path):
    return cli_json("query", str(path), "--layout", "Model", "--limit", "0", "--json")["entities"]


def assert_within(inner, outer, eps=0.01):
    assert inner[0] >= outer[0] - eps and inner[1] >= outer[1] - eps, (inner, outer)
    assert inner[2] <= outer[2] + eps and inner[3] <= outer[3] + eps, (inner, outer)


@pytest.mark.skipif(not MECH.exists(), reason="public mechanical sample not present")
def test_mechanical_constraints_are_not_plotted_labelled_or_framed_1329(tmp_path):
    ents = model_entities(MECH)
    constraints = [e for e in ents if is_constraint_layer(e["layer"])]
    # The constraints remain queryable: only plot output and framing drop them.
    assert len(constraints) == 17 and all(e["etype"] == "DIMENSION" for e in constraints)
    plotted = union([e["bbox"] for e in ents if e.get("bbox") and not is_constraint_layer(e["layer"])])
    assert plotted == pytest.approx([48.11, 22.57, 93.11, 67.57], abs=0.01)

    res, labels = render_with_labels(MECH, tmp_path)
    assert not [x["text"] for x in labels if is_constraint_layer(x.get("layer"))]
    assert labels == []
    assert res["bbox"] == pytest.approx(plotted, abs=0.01)
    assert inspect_bbox(MECH) == pytest.approx(plotted, abs=0.01)

    pdf = cli_json("render", str(MECH), "-o", str(tmp_path / "m.pdf"), "--json")
    assert pdf["pages"][0]["text_drawn"] == 0
    assert pdf["bbox"] == pytest.approx(plotted, abs=0.01)
    svg_path = tmp_path / "m.svg"
    svg = cli_json("render", str(MECH), "-o", str(svg_path), "--json")
    assert svg["text_elements"] == 0
    assert "BOLTHOLE" not in svg_path.read_text(encoding="utf-8", errors="ignore")
    # The part geometry itself still draws.
    assert pdf["pages"][0]["drawn_primitives"] > 0


@pytest.mark.skipif(not ARCH.exists(), reason="public architectural sample not present")
def test_architectural_constraints_do_not_stretch_the_frame_1329(tmp_path):
    ents = model_entities(ARCH)
    assert any(is_constraint_layer(e["layer"]) for e in ents)
    plotted = union([e["bbox"] for e in ents if e.get("bbox") and not is_constraint_layer(e["layer"])])
    res, labels = render_with_labels(ARCH, tmp_path)
    assert not [x for x in labels if is_constraint_layer(x.get("layer"))]
    assert_within(res["bbox"], plotted)
    assert_within(inspect_bbox(ARCH), plotted)


def _constraint_fixture(tmp_path: Path) -> Path:
    """A drawing whose `*ADSK_CONSTRAINTS` / `*ADSK_CONSTRAINTS_2` layers have their plot flag
    ON, plus look-alike layers (`ADSK_CONSTRAINTS`, `*ADSK_CONSTRAINTS_OLD`) that must plot."""
    doc = ezdxf.new("R2010")
    doc.layers.add("QQSYSCONSTRAINTQQ").dxf.plot = 1
    doc.layers.add("QQNUMBEREDCONSTRAINTQQ").dxf.plot = 1
    doc.layers.add("QQPREFIXEDLOOKALIKEQQ").dxf.plot = 1
    doc.layers.add("ADSK_CONSTRAINTS").dxf.plot = 1
    msp = doc.modelspace()
    msp.add_line((0, 0), (10, 10))
    msp.add_text("PLOTTED_LOOKALIKE", height=1,
                 dxfattribs={"layer": "ADSK_CONSTRAINTS"}).set_placement((1, 1))
    msp.add_text("PLOTTED_PREFIXED", height=1,
                 dxfattribs={"layer": "QQPREFIXEDLOOKALIKEQQ"}).set_placement((1, 4))
    msp.add_text("WIDTH=SYS_CONSTRAINT", height=1,
                 dxfattribs={"layer": "QQSYSCONSTRAINTQQ"}).set_placement((2, 14))
    msp.add_text("DEPTH=NUMBERED_CONSTRAINT", height=1,
                 dxfattribs={"layer": "QQNUMBEREDCONSTRAINTQQ"}).set_placement((2, 17))
    msp.add_line((-8, 0), (-8, 10), dxfattribs={"layer": "QQSYSCONSTRAINTQQ"})
    raw = tmp_path / "raw.dxf"
    doc.saveas(raw)
    # ezdxf refuses '*' in layer names, so rename the layers in the DXF text afterwards.
    out = tmp_path / "constraints.dxf"
    text = raw.read_text(encoding="utf-8")
    for placeholder, name in (("QQSYSCONSTRAINTQQ", "*ADSK_CONSTRAINTS"),
                              ("QQNUMBEREDCONSTRAINTQQ", "*ADSK_CONSTRAINTS_2"),
                              ("QQPREFIXEDLOOKALIKEQQ", "*ADSK_CONSTRAINTS_OLD")):
        text = text.replace(placeholder, name)
    out.write_text(text, encoding="utf-8")
    return out


def test_plot_flag_cannot_bring_constraints_back_but_lookalike_layers_still_plot_1329(tmp_path):
    path = _constraint_fixture(tmp_path)
    layers = {e["layer"] for e in model_entities(path)}
    assert {"*ADSK_CONSTRAINTS", "*ADSK_CONSTRAINTS_2", "*ADSK_CONSTRAINTS_OLD", "ADSK_CONSTRAINTS"} <= layers

    res, labels = render_with_labels(path, tmp_path)
    texts = {x["text"] for x in labels}
    assert "PLOTTED_LOOKALIKE" in texts
    # Only the whole system name is a constraint layer: a prefixed ordinary layer still plots.
    assert "PLOTTED_PREFIXED" in texts
    assert "WIDTH=SYS_CONSTRAINT" not in texts
    assert "DEPTH=NUMBERED_CONSTRAINT" not in texts
    # The constraint texts above (y=14, y=17) and line to the left (x=-8) must not frame the sheet.
    for frame in (res["bbox"], inspect_bbox(path)):
        assert frame[0] >= -0.01 and frame[1] >= -0.01, frame
        assert frame[3] <= 10.01, frame

    svg_path = tmp_path / "c.svg"
    cli_json("render", str(path), "-o", str(svg_path), "--json")
    svg = svg_path.read_text(encoding="utf-8", errors="ignore")
    assert "SYS_CONSTRAINT" not in svg
    assert "NUMBERED_CONSTRAINT" not in svg


def test_xref_on_a_constraint_layer_frames_neither_render_nor_inspect_1329(tmp_path):
    """An XREF inserted on a constraint layer never plots: `inspect` must not add its boxes back
    after the walk dropped it, so `inspect.bbox` stays equal to `render.bbox`."""
    child = ezdxf.new("R2010")
    child.modelspace().add_lwpolyline([(0, 0), (10, 0), (10, 10), (0, 10)], close=True)
    child.saveas(tmp_path / "child.dxf")

    host = ezdxf.new("R2010")
    host.layers.add("QQSYSCONSTRAINTQQ").dxf.plot = 1
    host.blocks.new(name="CHILD", dxfattribs={"flags": ezdxf.lldxf.const.BLK_XREF,
                                              "xref_path": "child.dxf"})
    msp = host.modelspace()
    msp.add_line((0, 0), (10, 10))
    msp.add_blockref("CHILD", (100, 100), dxfattribs={"layer": "QQSYSCONSTRAINTQQ"})
    raw = tmp_path / "raw_host.dxf"
    host.saveas(raw)
    path = tmp_path / "host.dxf"
    path.write_text(raw.read_text(encoding="utf-8").replace("QQSYSCONSTRAINTQQ", "*ADSK_CONSTRAINTS"),
                    encoding="utf-8")

    res = cli_json("render", str(path), "-o", str(tmp_path / "host.png"), "--json")
    assert res["bbox"] == pytest.approx([0, 0, 10, 10], abs=0.01)
    assert inspect_bbox(path) == pytest.approx(res["bbox"], abs=0.01)
