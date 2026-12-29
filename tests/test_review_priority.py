"""Public, generated fixtures for the cross-pipeline review."""

import itertools
import json
import os
import subprocess
from pathlib import Path

import ezdxf
import pytest


def cli(*args):
    binary = os.environ.get("MAIYULAO_CAD_BIN") or os.environ.get("CAD_BIN")
    if not binary:
        root = Path(__file__).resolve().parents[1] / "rust/cadpeek_rs/target"
        binary = max(root.glob("*/maiyulao-cad"), key=lambda p: p.stat().st_mtime_ns)
    return json.loads(subprocess.check_output([binary, *args, "--json"], timeout=60))


def rect(space, x, y, w, h):
    return space.add_lwpolyline(
        [(x, y), (x + w, y), (x + w, y + h), (x, y + h)], close=True
    )


def test_free_text_cannot_borrow_number(tmp_path):
    doc = ezdxf.new("R2010")
    m = doc.modelspace()
    for i, (key, value) in enumerate(
        [
            ("图名", ""),
            ("图号", "A-01"),
            ("比例", "1:100"),
            ("设计", "张三"),
            ("日期", "2024-01-01"),
        ]
    ):
        m.add_text(key, height=3.5).set_placement((330, 70 - i * 10))
        if value:
            m.add_text(value, height=3.5).set_placement((350, 70 - i * 10))
    for p in [(5, 290), (400, 290), (5, 5), (100, 200)]:
        m.add_text("NOTE", height=3.5).set_placement(p)
    doc.saveas(path := tmp_path / "labels.dxf")
    tb = cli("inspect", path)["inspect"]["title_block"]
    assert not tb.get("drawing_title")
    assert tb["drawing_no"] == "A-01"


def test_partially_clipped_multileader_length(tmp_path):
    from ezdxf.math import Vec2
    from ezdxf.render import ConnectionSide

    doc = ezdxf.new("R2010", units=4, setup=True)
    m = doc.modelspace()
    m.add_line((10, 10), (20, 10), dxfattribs={"layer": "WALL"})
    leader = m.add_multileader_mtext()
    leader.set_content("NOTE-1")
    leader.add_leader_line(ConnectionSide.left, [Vec2(15, 15), Vec2(60, 60)])
    leader.build(insert=Vec2(80, 80))
    doc.saveas(path := tmp_path / "ml.dxf")
    for limit in [40, 100, 200]:
        assert cli("measure", path, "--bbox", f"0,0,{limit},{limit}")[
            "total_linear_length"
        ] == pytest.approx(10)


@pytest.mark.parametrize("scale,units", [(1, 4), (0.5, 4), (2, 4), (1 / 25.4, 1)])
def test_roughness_units(tmp_path, scale, units):
    doc = ezdxf.new("R2010", units=units)
    space = doc.modelspace()
    rect(space, 0, 0, 80 * scale, 50 * scale).dxf.layer = "PART"
    points = [(27, 55), (30, 50), (36, 60), (44, 60)]
    for (a, b), (c, d) in itertools.pairwise(points):
        space.add_line((a * scale, b * scale), (c * scale, d * scale))
    for x, y, s in [(29.5, 55.5, "1.6"), (10, 70, "NOTES"), (10, 75, "PART")]:
        space.add_text(s, height=2.8 * scale).set_placement((x * scale, y * scale))
    doc.saveas(path := tmp_path / "rough.dxf")
    result = cli("audit", path, "--domain", "mcad", "--no-rotate")["mcad"]["pmi"]
    assert result["roughness_count"] == 1, result


def test_sheet_name_needs_border(tmp_path):
    for name in ["DATA1", "LEGEND"]:
        doc = ezdxf.new("R2010", units=4)
        m = doc.modelspace()
        rect(m, 0, 0, 841, 594)
        b = doc.blocks.new(name)
        for i in range(4):
            m.add_text("TEXT", height=6).set_placement((100, 200 + i * 20))
            b.add_text("NOTE", height=6).set_placement((0, i * 20))
            b.add_line((0, i * 20), (60, i * 20))
        m.add_blockref(name, (900, 100))
        doc.saveas(path := tmp_path / f"{name}.dxf")
        assert cli("inspect", path)["inspect"]["frames"]["frame_count"] == 1


def grid(space, xs, ys):
    for x in xs:
        space.add_line((x, ys[0]), (x, ys[-1]))
    for y in ys:
        space.add_line((xs[0], y), (xs[-1], y))


def test_nested_cells_repeatable(tmp_path):
    doc = ezdxf.new("R2010", units=4)
    m = doc.modelspace()
    for tag, xs, ys in [
        ("A", [0, 30, 60, 90], [0, 20, 40, 60]),
        ("B", [63, 75, 87], [43, 50, 57]),
    ]:
        grid(m, xs, ys)
        for i, (x, y) in enumerate((x, y) for y in ys[:-1] for x in xs[:-1]):
            if tag == "A" and i == 8:
                continue
            m.add_text(f"{tag}{i + 1}", height=2).set_placement((x + 2, y + 2))
    doc.saveas(path := tmp_path / "nested.dxf")
    runs = [cli("inspect", path)["inspect"]["grid_tables"] for _ in range(10)]
    assert runs[0] and all(x == runs[0] for x in runs)
    assert "B4" in json.dumps(runs[0])


def test_equal_title_tables_repeatable(tmp_path):
    doc = ezdxf.new("R2010", units=4)
    m = doc.modelspace()
    rect(m, 0, 0, 1000, 700)
    for x, scale, date in [(450, "1:100", "2020-01-01"), (650, "1:50", "2021-02-02")]:
        grid(m, [x, x + 75, x + 150], [10, 40, 70])
        for i, val in enumerate(["SCALE", scale, "DATE", date]):
            m.add_text(val, height=5).set_placement(
                (x + 5 + 75 * (i % 2), 50 - 30 * (i // 2))
            )
    for i in range(3):
        m.add_text("NOTES", height=5).set_placement((50, 650 - i * 20))
    doc.saveas(path := tmp_path / "equal.dxf")
    runs = [cli("inspect", path)["inspect"] for _ in range(10)]
    chosen = runs[0]["title_block"]["scale"]
    assert chosen in ("1:100", "1:50")
    for run in runs:
        assert run["title_block"]["scale"] == chosen
        assert run["frames"]["frames"][0]["title_block"]["scale"] == chosen


def test_equal_sub_views_repeatable(tmp_path):
    from ezdxf.enums import TextEntityAlignment

    doc = ezdxf.new("R2010", units=4)
    m = doc.modelspace()
    rect(m, 0, 0, 1000, 700)
    for x in [100, 440]:
        rect(m, x, 200, 300, 300)
        m.add_line((x + 150, 200), (x + 150, 500))
        m.add_line((x, 350), (x + 300, 350))
    m.add_text("A-A", height=10).set_placement(
        (420, 550), align=TextEntityAlignment.MIDDLE_CENTER
    )
    for i in range(3):
        m.add_text("NOTES", height=5).set_placement((850, 80 - i * 20))
    doc.saveas(path := tmp_path / "views.dxf")
    runs = [cli("inspect", path)["inspect"]["sub_views"] for _ in range(10)]
    assert "A-A" in json.dumps(runs[0])
    assert all(x == runs[0] for x in runs)


def test_raster_crop_alignment(tmp_path):
    import pymupdf
    from PIL import Image

    doc = ezdxf.new("R2010", units=4)
    img = Image.new("RGB", (1000, 1000), "white")
    img.paste("red", (498, 0, 502, 1000))
    img.save(tmp_path / "stripe.png")
    ref = doc.add_image_def(filename="stripe.png", size_in_pixel=(1000, 1000))
    m = doc.modelspace()
    m.add_image(ref, insert=(0, 0), size_in_units=(1000, 1000))
    m.add_line((500, 0), (500, 1000))
    doc.saveas(path := tmp_path / "stripe.dxf")
    out = tmp_path / "crop.png"
    cli(
        "render",
        path,
        "--bbox",
        "499.5,499.5,500.5,500.5",
        "-o",
        out,
        "--theme",
        "light",
    )
    with Image.open(out) as image:
        for y in [0.15, 0.5, 0.85]:
            r, g, b = image.convert("RGB").getpixel(
                (image.width // 3, int(image.height * y))
            )
            assert r > 180 and g < 80 and b < 80, (r, g, b)
    pdf = tmp_path / "crop.pdf"
    cli("render", path, "--bbox", "480,480,520,520", "-o", pdf, "--theme", "light")
    with pymupdf.open(pdf) as rendered:
        page = rendered[0]
        info = page.get_image_info()[0]
        x0, y0, x1, y1 = info["bbox"]
        assert (x0 + x1) / 2 == pytest.approx(page.rect.width / 2, abs=1)
        assert (y0 + y1) / 2 == pytest.approx(page.rect.height / 2, abs=1)
        assert (x1 - x0) == pytest.approx(y1 - y0, rel=1e-4)


@pytest.mark.parametrize("units,scale", [(4, 1000), (6, 1), (1, 1000 / 25.4)])
def test_axes_in_physical_units(tmp_path, units, scale):
    doc = ezdxf.new("R2010", units=units)
    m = doc.modelspace()
    for i in range(3):
        x = i * 6 * scale
        m.add_line((x, 0), (x, 10 * scale), dxfattribs={"layer": "AXIS"})
        m.add_circle((x, -0.3 * scale), 0.3 * scale, dxfattribs={"layer": "AXIS"})
        m.add_text(str(i + 1), height=0.22 * scale).set_placement(
            (x - 0.06 * scale, -0.4 * scale)
        )
    m.add_circle((7.9 * scale, 4 * scale), 0.1 * scale, dxfattribs={"layer": "PROBE"})
    doc.saveas(path := tmp_path / "axes.dxf")
    (entity,) = cli("query", path, "--layer", "PROBE", "--with-axes")["entities"]
    assert "2-3" in entity["axis_location"], entity


def test_frame_attributes_are_local(tmp_path):
    doc = ezdxf.new("R2010", units=4)
    block = doc.blocks.new("TB")
    rect(block, 0, 0, 180, 60)
    for tag, y in [("DWG_NO", 45), ("DWG_TITLE", 25), ("SCALE", 5)]:
        block.add_attdef(tag, (5, y), height=4)
    space = doc.modelspace()
    for x, no, title in [
        (0, "A-01", "FIRST SHEET PLAN"),
        (1000, "A-02", "SECOND SHEET SECTION"),
    ]:
        rect(space, x, 0, 841, 594)
        for i in range(4):
            space.add_text(f"Sample {i}", height=6).set_placement(
                (x + 180, 250 + i * 50)
            )
        space.add_blockref("TB", (x + 650, 10)).add_auto_attribs(
            {"DWG_NO": no, "DWG_TITLE": title, "SCALE": "1:100"}
        )
    rect(space, 2100, 10, 100, 80)
    doc.saveas(path := tmp_path / "frames.dxf")
    frames = cli("inspect", path)["inspect"]["frames"]["frames"]
    assert sorted(f["drawing_no"] for f in frames) == ["A-01", "A-02"]


@pytest.mark.parametrize("scale", [0.5, 1, 2, 100])
def test_inline_values_preserve_source(tmp_path, scale):
    doc = ezdxf.new("R2010", units=4)
    space = doc.modelspace()
    rect(space, 0, 0, 420 * scale, 297 * scale)
    rect(space, 10 * scale, 10 * scale, 400 * scale, 277 * scale)
    for x in [200, 265, 330, 395]:
        space.add_line((x * scale, 30 * scale), (x * scale, 60 * scale))
    for y in [30, 45, 60]:
        space.add_line((200 * scale, y * scale), (395 * scale, y * scale))
    for i, field in enumerate(
        [
            "DRAWN BY J. SMITH",
            "CHECKED BY K. LEE",
            "DATE 2024.01.15",
            "TITLE GROUND  FLOOR PLAN",
            "REV B",
            "DWG NO A1.01",
        ]
    ):
        space.add_text(
            field, height=3 * scale, dxfattribs={"width": 0.7}
        ).set_placement(((202 + i % 3 * 65) * scale, (50 - i // 3 * 15) * scale))
    doc.saveas(path := tmp_path / "cells.dxf")
    tb = cli("inspect", path)["inspect"]["title_block"]
    assert tb["drawing_no"] == "A1.01"
    assert tb["date"] == "2024.01.15"
    assert tb["drawing_title"] == "GROUND  FLOOR PLAN"


def test_unfilled_title_cannot_borrow_next_row(tmp_path):
    doc = ezdxf.new("R2010", units=4)
    space = doc.modelspace()
    rect(space, 0, 0, 420, 297)
    for x in (300, 340, 400):
        space.add_line((x, 20), (x, 60))
    for y in (20, 30, 40, 50, 60):
        space.add_line((300, y), (400, y))
    for i, (label, val) in enumerate(
        [("图名", ""), ("审核人签字", "李四"), ("图号", "A-01"), ("比例", "1:100")]
    ):
        space.add_text(label, height=3.5).set_placement((303, 53 - i * 10))
        if val:
            space.add_text(val, height=3.5).set_placement((375, 53 - i * 10))
    doc.saveas(path := tmp_path / "blank.dxf")
    tb = cli("inspect", path)["inspect"]["title_block"]
    assert tb["drawing_no"] == "A-01"
    assert not tb["drawing_title"]


def test_unknown_units_cannot_match_claim(tmp_path):
    doc = ezdxf.new("R2010", units=0)
    space = doc.modelspace()
    rect(space, 0, 0, 600, 400)
    space.add_text("S=0.24m2", height=5).set_placement((300, 200))
    doc.saveas(path := tmp_path / "units.dxf")
    result = cli("audit", path)
    assert result["area_m2_unavailable_reason"]
    assert result["top_loops"][0]["area_m2"] is None
    (check,) = result["area_checks"]
    assert check["status"] == "unit_unknown"
    assert check["matched_loop_area_m2"] is None


def test_viewport_uses_model_occlusion(tmp_path):
    doc = ezdxf.new("R2010", units=6)
    doc.header["$TILEMODE"] = 0
    m = doc.modelspace()
    rect(m, 0, 0, 10, 10)
    rect(m, 20, 0, 10, 10)
    m.add_wipeout([(-1, -1), (11, -1), (11, 11), (-1, 11)])
    p = doc.layout("Layout1")
    vp = p.add_viewport(
        center=(200, 200), size=(400, 200), view_center_point=(15, 5), view_height=20
    )
    vp.dxf.id = 2
    doc.saveas(path := tmp_path / "wipeout.dxf")
    model = cli("measure", path, "--layout", "Model", "--loops")
    sheet = cli("measure", path, "--layout", "Layout1")
    assert model["total_net_area"] == pytest.approx(100)
    assert sheet["viewports"][0]["model"]["total_gross_area"] == pytest.approx(100)


def test_block_layer_zero_inherits_visible_parent(tmp_path):
    doc = ezdxf.new("R2010", units=4)
    doc.layers.add("VISIBLE")
    doc.layers.get("0").off()
    b = doc.blocks.new("B")
    rect(b, 0, 0, 100, 50)
    doc.modelspace().add_blockref("B", (0, 0), dxfattribs={"layer": "VISIBLE"})
    doc.saveas(path := tmp_path / "inherit.dxf")
    bbox = cli("inspect", path)["inspect"]["bbox"]
    assert bbox["width"] == pytest.approx(100)
    assert bbox["height"] == pytest.approx(50)


def test_native_paper_text_and_layers(tmp_path):
    doc = ezdxf.new("R2010", units=4)
    paper = doc.layout("Layout1")
    rect(paper, 0, 0, 100, 100)
    paper.add_text("NATIVE", height=2).set_placement((25, 25))
    doc.modelspace().add_text(
        "MODEL", height=2, dxfattribs={"layer": "modelonly"}
    ).set_placement((30, 30))
    vp = paper.add_viewport(
        center=(50, 50), size=(100, 100), view_center_point=(50, 50), view_height=100
    )
    vp.dxf.id = 2
    doc.saveas(path := tmp_path / "paper.dxf")
    args = [path, "--layout", "Layout1"]
    loops = cli("measure", *args, "--loops")["loops"]
    assert loops[0]["contained_texts"] == ["NATIVE"]
    assert all(row["layer"] != "modelonly" for row in cli("measure", *args)["by_layer"])


def test_hidden_block_geometry_and_attributes_do_not_expand_frame(tmp_path):
    doc = ezdxf.new("R2010", units=4)
    doc.layers.add("HIDDEN").off()
    block = doc.blocks.new("BOX")
    rect(block, 0, 0, 100, 50)
    block.add_line((0, 0), (1000, 1000), dxfattribs={"layer": "HIDDEN"})
    ins = doc.modelspace().add_blockref("BOX", (0, 0))
    ins.add_attrib("ID", "HIDDEN_TEXT", (500, 500), dxfattribs={"layer": "HIDDEN"})
    doc.saveas(path := tmp_path / "hidden.dxf")
    result = cli("inspect", path)["inspect"]
    assert all(t["text"] != "HIDDEN_TEXT" for t in result["texts"])
    assert result["bbox"]["xmax"] == pytest.approx(100)


def test_curved_room_and_containment(tmp_path):
    doc = ezdxf.new("R2010", units=4)
    doc.layers.add("WALL")
    space = doc.modelspace()
    for pad in (0, 200):
        space.add_lwpolyline(
            [
                (-pad, -pad, 0),
                (4000 + pad, -pad, 0),
                (4000 + pad, 3000 + pad, 0.1),
                (-pad, 3000 + pad, 0),
            ],
            format="xyb",
            close=True,
            dxfattribs={"layer": "WALL"},
        )
    space.add_text("ROOM", height=120).set_placement((1500, 1500))
    doc.saveas(path := tmp_path / "wall.dxf")
    args = [path, "--domain", "aec", "--no-rotate"]
    rooms = cli("audit", *args)["aec"]["virtual_rooms"]
    assert rooms[0]["area_cad"] == pytest.approx(12534398.48, rel=1e-3)
    assert not cli("audit", *args, "--layer", "0")["aec"]["virtual_rooms"]
    assert cli("audit", *args, "--layer", "WALL")["aec"]["virtual_rooms"]
    assert not cli("audit", *args, "--bbox", "1000,1000,3000,2500")["aec"][
        "virtual_rooms"
    ]


def test_nonuniform_small_insert(tmp_path):
    doc = ezdxf.new("R2010", units=6)
    rect(doc.blocks.new("SQ"), 0, 0, 1000, 1000)
    doc.modelspace().add_blockref(
        "SQ", (0, 0), dxfattribs={"xscale": 0.001, "yscale": 0.0005}
    )
    doc.saveas(path := tmp_path / "small.dxf")
    (ent,) = cli("query", path, "--type", "LWPOLYLINE")["entities"]
    assert ent["length"] == pytest.approx(3)
    assert ent["area"] == pytest.approx(0.5)


@pytest.mark.parametrize("units", [0, 4])
def test_arc_wall_and_inferred_units(tmp_path, units):
    import math

    doc = ezdxf.new("R2010", units=units)
    doc.layers.add("WALL")
    space = doc.modelspace()
    for pad in (0, 200):
        attr = {"layer": "WALL"}
        r = 2000 + pad
        for a, b in [
            ((-r, 3000), (-r, -pad)),
            ((-r, -pad), (r, -pad)),
            ((r, -pad), (r, 3000)),
        ]:
            space.add_line(a, b, dxfattribs=attr)
        space.add_arc((0, 3000), r, 0, 180, dxfattribs=attr)
    space.add_text("ROOM", height=120).set_placement((0, 1500))
    doc.saveas(path := tmp_path / "arc-room.dxf")
    result = cli("audit", path, "--domain", "aec", "--no-rotate")["aec"]
    room = result["virtual_rooms"][0]
    assert room["area_cad"] == pytest.approx(12000000 + math.pi * 2000000, rel=0.001)
    if units == 0:
        assert result["virtual_rooms_meta"]["unit_inferred"]
        assert room.get("area_m2") is None
        assert result.get("virtual_rooms_total_area_m2") is None


def test_sparse_block_keeps_top_level_line(tmp_path):
    doc = ezdxf.new("R2010", units=4)
    block = doc.blocks.new("GRIDB")
    for i in range(12):
        block.add_line((i, 0), (i, 10))
    doc.modelspace().add_blockref("GRIDB", (0, 0))
    doc.modelspace().add_line((0, 50), (40, 50))
    doc.saveas(path := tmp_path / "sparse.dxf")
    bbox = cli("inspect", path)["inspect"]["bbox"]
    assert bbox["xmax"] == 40 and bbox["ymax"] == 50


def test_svg_preserves_layer_runs(tmp_path):
    import xml.etree.ElementTree as ET

    doc = ezdxf.new("R2010", units=4)
    for name in ("A", "B"):
        doc.layers.add(name)
    for i, name in enumerate(("A", "B", "A")):
        doc.modelspace().add_line((0, i), (100, i), dxfattribs={"layer": name})
    doc.saveas(path := tmp_path / "layers.dxf")
    out = tmp_path / "layers.svg"
    cli("render", path, "-o", out)
    assert [
        g.attrib["data-layer"] for g in ET.parse(out).iter() if "data-layer" in g.attrib
    ] == ["A", "B", "A"]


def test_xref_host_layer_is_authoritative(tmp_path):
    from ezdxf import xref

    child = ezdxf.new("R2010", units=4)
    for i, name in enumerate(("VISIBLE", "HIDDEN")):
        child.layers.add(name)
        child.modelspace().add_line(
            (0, 0), (10, 10 + 100 * i), dxfattribs={"layer": name}
        )
    child.saveas(tmp_path / "child.dxf")
    doc = ezdxf.new("R2010", units=4)
    doc.layers.add("XR|HIDDEN").off()
    doc.layers.add("XR|VISIBLE")
    xref.attach(doc, block_name="XR", filename="child.dxf")
    doc.saveas(path := tmp_path / "host.dxf")
    out = tmp_path / "host.svg"
    cli("render", path, "-o", out)
    svg = out.read_text()
    assert "VISIBLE" in svg and "HIDDEN" not in svg


def test_floor_pattern_not_subtracted(tmp_path):
    doc = ezdxf.new("R2010", units=4)
    space = doc.modelspace()
    for pad in (0, 200):
        rect(space, -pad, -pad, 4000 + 2 * pad, 3000 + 2 * pad).dxf.layer = "WALL"
    space.add_text("ROOM", height=120).set_placement((1800, 1500))
    for x in range(600, 4000, 600):
        space.add_line((x, 0), (x, 3000), dxfattribs={"layer": "FLOOR-PATTERN"})
    for y in range(600, 3000, 600):
        space.add_line((0, y), (4000, y), dxfattribs={"layer": "FLOOR-PATTERN"})
    doc.saveas(path := tmp_path / "floor.dxf")
    rooms = cli("audit", path, "--domain", "aec")["aec"]["virtual_rooms"]
    assert [r["area_cad"] for r in rooms] == [12000000]


@pytest.mark.parametrize("scale", [0.5, 1, 2, 100])
def test_title_grid_relative_snap(tmp_path, scale):
    doc = ezdxf.new("R2010", units=4)
    space = doc.modelspace()
    rect(space, 0, 0, 1000 * scale, 700 * scale)
    for x in (700, 790, 980):
        space.add_line((x * scale, 20 * scale), (x * scale, 110 * scale))
    for y in (20, 50, 80, 110):
        space.add_line((700.4 * scale, y * scale), (979.6 * scale, y * scale))
    for i, (label, value) in enumerate(
        [("DRAWING NO", "S-02"), ("SCALE", "1:50"), ("DATE", "2021-02-02")]
    ):
        for x, t in [(704, label), (797, value), (20, "notes")]:
            space.add_text(t, height=8 * scale).set_placement(
                (x * scale, (90 - 30 * i) * scale)
            )
    doc.saveas(path := tmp_path / "snap.dxf")
    tb = cli("inspect", path)["inspect"]["title_block"]
    assert tb["drawing_no"] == "S-02"
    assert tb["scale"] == "1:50"


def test_wide_column_survives_clustering(tmp_path):
    doc = ezdxf.new("R2010", units=4)
    space = doc.modelspace()
    rect(space, 0, 0, 420, 297)
    rect(space, 10, 10, 400, 277)
    for x in (230, 290, 350, 410):
        space.add_line((x, 10), (x, 50))
    for y in (10, 30, 50):
        space.add_line((230, y), (410, y))
    for i, (label, val) in enumerate(
        [
            ("DRAWN BY", "J. SMITH"),
            ("CHECKED BY", "K. LEE"),
            ("DATE", "2024.01.15"),
            ("TITLE", "GF PLAN"),
            ("SCALE", "1:100"),
            ("DWG NO", "A-01"),
        ]
    ):
        x, y = 233 + 60 * (i % 3), 50 - 20 * (i // 3)
        space.add_text(label, height=2).set_placement((x, y - 5))
        space.add_text(val, height=3.5).set_placement((x, y - 14))
    doc.saveas(path := tmp_path / "wide.dxf")
    tb = cli("inspect", path)["inspect"]["title_block"]
    assert tb["date"] == "2024.01.15" and tb["drawing_no"] == "A-01"


def test_tied_extent_clusters_are_repeatable(tmp_path):
    doc = ezdxf.new("R2010", units=4)
    for x in (0, 100):
        corners = [(x, 0), (x + 1, 0), (x + 1, 1), (x, 1), (x, 0)]
        for a, b in itertools.pairwise(corners):
            doc.modelspace().add_line(a, b)
    doc.modelspace().add_line((900, 0), (900.001, 0))
    doc.saveas(path := tmp_path / "tied.dxf")
    results = [cli("inspect", path)["inspect"]["bbox"] for _ in range(8)]
    assert all(b == results[0] for b in results)


def test_symbol_cap_marks_partial_result(tmp_path):
    doc = ezdxf.new("R2010", units=4)
    space = doc.modelspace()
    for i in range(4010):
        space.add_circle((i % 100 * 60, i // 100 * 60), 3)
    doc.saveas(path := tmp_path / "symbols.dxf")
    result = cli("query", path, "--like-bbox=-5,-5,5,5", "--limit", "0")
    assert result["truncated"]
    assert "hypothesis_cap_reached" in result["degraded_reasons"]


def test_table_segment_budget_is_visible(tmp_path):
    doc = ezdxf.new("R2010", units=4)
    space = doc.modelspace()
    block = doc.blocks.new("SYM")
    for i in range(15):
        rect(block, i * 4, 0, 2, 2)
    for i in range(2010):
        space.add_blockref("SYM", (i % 50 * 65, i // 50 * 8))
    for i in range(6):
        space.add_text(f"Label {i}", height=2).set_placement((5, 5 * i))
    doc.saveas(path := tmp_path / "segments.dxf")
    info = cli("inspect", path)["inspect"]
    assert info["grid_tables_skipped_reason"] == "segment_budget_exhausted"
    assert "grid_tables_segment_budget_exhausted" in info["degraded_reasons"]


def test_local_unit_conflict_survives_bbox(tmp_path):
    doc = ezdxf.new("R2010", units=4, setup=True)
    space = doc.modelspace()
    for x in (0, 300):
        rect(space, x, 0, 100, 100)
    for angle, end in [(0, (100, 0)), (90, (0, 100))]:
        space.add_linear_dim(
            base=(-5, -5), p1=(0, 0), p2=end, angle=angle, dimstyle="Standard"
        ).render()
    space.add_text("说明：其余尺寸均以cm计", height=3).set_placement((0, 120))
    space.add_text("大样图尺寸以mm计", height=3).set_placement((300, 120))
    doc.saveas(path := tmp_path / "mixed-units.dxf")
    result = cli("measure", path, "--bbox", "290,-5,410,110")
    assert (
        result["area_m2_unavailable_reason"] == "mixed_local_and_global_units_in_bbox"
    )
    assert result.get("total_net_area_m2") is None


def test_normalized_window_follows_actual_render(tmp_path):
    from PIL import Image

    doc = ezdxf.new("R2010", units=4)
    space = doc.modelspace()
    rect(space, 0, 0, 1000, 50)
    space.add_text("EDGE", height=3).set_placement((5, 25))
    doc.saveas(path := tmp_path / "narrow.dxf")
    out = tmp_path / "narrow.png"
    cli("render", path, "-o", out, "--theme", "light", "--max-px", "1200")
    with Image.open(out) as im:
        ink = im.convert("L").point(lambda n: 255 if n < 170 else 0)
        left, _, right, _ = ink.getbbox()
        assert right - left > im.width * 0.85
        start = left / im.width
    result = cli(
        "query",
        path,
        "--type",
        "ANY_TEXT",
        "--norm",
        f"{start - 0.005},0.1,{start + 0.02},0.9",
    )
    assert result["total"] == 1
