"""Query and render report the same direct and indirect SHX dependencies as inspect."""

import cmath
import json
import math
import os
import re
import struct
import subprocess
from pathlib import Path

import ezdxf
import pytest
from common import cad_bin


# These tests pin the fonts a drawing brings with it and the built-in shapes, so a font
# directory of the machine must not stand in for them.
_ENV = {k: v for k, v in os.environ.items() if k not in ("MAIYULAO_SHX_DIR", "CADPEEK_SHX_DIR")}


def _cli(*args):
    return json.loads(subprocess.check_output([cad_bin(), *args, "--json"], timeout=60, env=_ENV))


def _write_shapes(path: Path, shapes: dict[int, bytes]):
    """A compiled shape file: header, index of (number, length), then each `name\\0 bytes 0`."""
    bodies = {number: b"S%d\0" % number + spec + b"\0" for number, spec in sorted(shapes.items())}
    out = b"AutoCAD-86 shapes 1.0\r\n\x1a" + struct.pack("<HHH", min(bodies), max(bodies), len(bodies))
    out += b"".join(struct.pack("<HH", number, len(body)) for number, body in bodies.items())
    path.write_bytes(out + b"".join(bodies.values()))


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


def _shape_line(path: Path, font: str, number: int):
    """A line of 10 units dash and 10 units gap, with a shape of 2 units per shape unit in the gap."""
    doc = ezdxf.new("R2013")
    doc.styles.get_shx(font)
    pattern = f"A,10,-5,[{number},{font},x=-2,s=2],-5"
    doc.linetypes.add("Marks", pattern=pattern, length=20)
    doc.modelspace().add_line((0, 0), (100, 0), dxfattribs={"linetype": "Marks"})
    doc.saveas(path)


def test_linetype_shape_stands_in_its_gap(tmp_path: Path):
    """The offset of a mark starts at the end of its own pattern element (#803)."""
    path = tmp_path / "box.dxf"
    _shape_line(path, "ltypeshp.shx", 132)
    svg = path.with_suffix(".svg")
    out = _cli("render", path, "-o", svg)
    assert not out["degraded"]
    data = re.search(r' d="([^"]+)"', svg.read_text())[1]
    dashes, sides = [], []
    axis = re.match(r"M[-\d.]+ ([-\d.]+)H", data)[1]
    for x, y, kind, end in re.findall(r"M([-\d.]+) ([-\d.]+)([HV])([-\d.]+)", data):
        if kind == "H" and y == axis:
            dashes.append((float(x), float(end)))
        elif kind == "V":
            sides.append(float(x))
    unit = (dashes[1][0] - dashes[0][0]) / 20
    marks = sorted({round((x - dashes[0][0]) / unit, 1) for x in sides})
    assert marks[:4] == [13, 17, 33, 37], (marks, data)


def test_a_shape_file_beside_the_drawing_wins_over_the_built_in_shapes(tmp_path: Path):
    """Only a missing ltypeshp.shx is replaced by the built-in outlines (#803)."""
    # Shape 132 of this file is one stroke of 1 unit straight up (vector byte 0x14).
    _write_shapes(tmp_path / "ltypeshp.shx", {132: b"\x14"})
    path = tmp_path / "own.dxf"
    _shape_line(path, "ltypeshp.shx", 132)
    svg = path.with_suffix(".svg")
    out = _cli("render", path, "-o", svg)
    assert not out["degraded"], out
    data = re.search(r' d="([^"]+)"', svg.read_text())[1]
    axis = re.match(r"M[-\d.]+ ([-\d.]+)H", data)[1]
    dashes = [(float(x), float(end)) for x, y, end in re.findall(r"M([-\d.]+) ([-\d.]+)H([-\d.]+)", data)]
    unit = (dashes[1][0] - dashes[0][0]) / 20
    strokes = re.findall(r"M([-\d.]+) ([-\d.]+)V([-\d.]+)", data)
    # Every mark is the file's single upward stroke of s=2 units at the mark's origin: no box.
    assert strokes, data
    assert all(y == axis for _, y, _ in strokes), data
    assert {round((float(y) - float(end)) / unit, 1) for _, y, end in strokes} == {2.0}, data
    marks = sorted({round((float(x) - dashes[0][0]) / unit, 1) for x, _, _ in strokes})
    assert marks[:2] == [13, 33], (marks, data)
    assert all(y == axis for x, y, end in re.findall(r"M([-\d.]+) ([-\d.]+)H([-\d.]+)", data)), data


@pytest.mark.parametrize(
    "font, number, placeholder",
    [("ltypeshp.shx", 132, False), ("ltypeshp.shx", 200, True), ("absent_803.shx", 132, True)],
)
def test_xref_shapes_use_the_styles_of_their_own_file(tmp_path: Path, font, number, placeholder):
    _shape_line(tmp_path / "child.dxf", font, number)
    host = ezdxf.new("R2013")
    # The host has its own first shape file, which the lines of the xref never use.
    host.styles.get_shx("absent_803.shx" if font == "ltypeshp.shx" else "ltypeshp.shx")
    host.add_xref_def("child.dxf", "CHILD")
    host.modelspace().add_blockref("CHILD", (0, 0))
    path = tmp_path / "host.dxf"
    host.saveas(path)
    out = _cli("render", path, "-o", tmp_path / "host.svg")
    assert out["unsupported_kinds"] == (["SHAPE"] if placeholder else [])
    if not placeholder:
        assert not out["degraded"], out


@pytest.mark.parametrize("line", [((0, 0), (100, 0)), ((100, 0), (0, 0)), ((0, 0), (0, 100)), ((0, 100), (0, 0))])
@pytest.mark.parametrize("upright", [False, True])
def test_linetype_text_stands_in_its_gap(tmp_path: Path, line, upright):
    """The offset of a text leads to the left end of its baseline, also when the text is flipped (#803)."""
    doc = ezdxf.new("R2013")
    pattern = 'A,10,-5,["GAS",Standard,s=2,x=-4,y=-1],-10'
    marks = doc.linetypes.add("Marks", pattern=pattern, length=25)
    if upright:
        tags = marks.pattern_tags.tags
        kind = tags.index((74, 2))  # a text
        tags[kind] = type(tags[kind])(74, 2 | 8)
    doc.modelspace().add_line(*line, dxfattribs={"linetype": "Marks"})
    path = tmp_path / "gas.dxf"
    doc.saveas(path)
    svg = path.with_suffix(".svg")
    _cli("render", path, "-o", svg)
    image = svg.read_text()

    data = re.search(r'<path[^>]* d="([^"]+)"', image)[1]
    points = [complex(float(x), float(y)) for x, y in re.findall(r"M([-\d.]+) ([-\d.]+)", data)]
    step = (points[1] - points[0]) / 25  # one unit along the line, as drawn
    tag, text = re.search(r"<text([^>]*)>([^<]*)</text>", image).groups()
    attributes = dict(re.findall(r'([\w-]+)="([^"]*)"', tag))
    number = lambda name: float(attributes[name])  # noqa: E731
    degrees, *center = (
        map(float, re.findall(r"[-\d.]+", attributes["transform"])) if "transform" in attributes else (0, 0, 0)
    )
    width = number("textLength")
    left = {"start": 0, "middle": -width / 2, "end": -width}[attributes.get("text-anchor", "start")]
    top = -number("font-size") / 1.28  # the font size of the height of the text
    turn = cmath.exp(1j * math.radians(degrees))
    corners = [
        ((complex(number("x") + x, number("y") + y) - complex(*center)) * turn + complex(*center) - points[0]) / step
        for x in (left, left + width)
        for y in (0, top)
    ]
    along, across = [c.real for c in corners], [c.imag for c in corners]
    assert text == "GAS"
    assert min(along) == pytest.approx(11, abs=0.05) and max(along) < 25, corners
    assert (min(across), max(across)) == pytest.approx((-1, 1), abs=0.05), corners
    upside_down = abs((degrees + 180) % 360 - 180) > 90.5
    assert upside_down == (line[0][0] > line[1][0] and not upright)


@pytest.mark.parametrize("with_file", [True, False])
def test_geojson_tiles_draw_a_shape_from_its_file(tmp_path: Path, with_file: bool):
    """A `SHAPE` draws from its file in every output, not only where complex linetypes expand (#803).

    GeoJSON tiles expand no complex linetype. They must still draw the strokes that their own
    bounds measure, and keep the placeholder only for a shape whose file is missing.
    """
    if with_file:
        # Shape 7 of this file is one stroke of 8 units straight up (vector byte 0x84).
        _write_shapes(tmp_path / "marks_803.shx", {7: b"\x84"})
    doc = ezdxf.new("R2013")
    doc.styles.get_shx("marks_803.shx")
    doc.modelspace().add_line((0, 0), (10, 0))
    doc.modelspace().add_shape("S7", insert=(5, 0), size=10)
    path = tmp_path / "shape.dxf"
    doc.saveas(path)

    out = _cli("render", path, "-o", tmp_path / "tiles", "--tiles", "--format", "geojson", "--max-zoom", "0")
    features = json.loads((tmp_path / "tiles" / "features.geojson").read_text())["features"]
    labels = [f["properties"].get("text") for f in features if f["properties"]["etype"] == "TEXT"]
    lines = [f["geometry"]["coordinates"] for f in features if f["geometry"]["type"] == "LineString"]
    top = max(y for f in features for _, y in _coordinates(f["geometry"]))
    if with_file:
        assert [[5.0, 0.0], [5.0, 80.0]] in lines, features
        assert labels == [] and top == 80.0, features
        assert out["cad_bbox"][3] >= 80.0, out["cad_bbox"]
    else:
        assert labels == ["S7"], features
        assert top < 80.0 and out["cad_bbox"][3] < 80.0, (features, out["cad_bbox"])


def _coordinates(geometry):
    """Every point of a GeoJSON geometry."""
    if geometry["type"] == "Point":
        return [geometry["coordinates"]]
    if geometry["type"] == "LineString":
        return geometry["coordinates"]
    return [p for ring in geometry["coordinates"] for p in ring]
