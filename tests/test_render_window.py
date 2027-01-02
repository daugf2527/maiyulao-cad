"""Check one CAD window in the raster, searchable PDF and SVG backends."""
import json
import os
from pathlib import Path
import subprocess
import struct
import xml.etree.ElementTree as ET
import zlib

import pytest

ezdxf = pytest.importorskip("ezdxf")
np = pytest.importorskip("numpy")
pymupdf = pytest.importorskip("pymupdf")
Image = pytest.importorskip("PIL.Image")


def run(verb, path, layout, *args):
    binary = os.environ.get("MAIYULAO_CAD_BIN")
    if not binary:
        binary = Path(__file__).parents[1] / "rust/cadpeek_rs/target/debug/maiyulao-cad"
        if not binary.is_file():
            pytest.skip("Build the CLI or set MAIYULAO_CAD_BIN")
    raw = subprocess.check_output(
        [binary, verb, path, "--layout", layout, "--no-rotate", "--json", *args],
        timeout=45,
    )
    result = json.loads(raw)
    assert result["ok"]
    return result


def sheet(path, layout):
    doc = ezdxf.new("R2010", units=4)
    doc.layers.add("OFF", color=3).off()
    doc.layers.add("FRZ", color=5).freeze()
    doc.layers.add("NO_PLOT", color=5, dxfattribs={"plot": 0})
    doc.linetypes.add("REAL_DASH", pattern=[10, 6, -4])
    model = doc.modelspace()
    model.add_line((5, 10), (95, 10), dxfattribs={"color": 1, "linetype": "REAL_DASH"})
    line = model.add_line((5, 20), (95, 20), dxfattribs={"color": 1})
    model.add_wipeout([(37, 16), (63, 16), (63, 24), (37, 24)])
    model.add_line((50, 16), (50, 24), dxfattribs={"color": 3})
    for layer, y in [("OFF", 30), ("FRZ", 35), ("NO_PLOT", 40)]:
        model.add_line((5, y), (95, y), dxfattribs={"layer": layer})
    texts = [(-18, 54, "M"*6+"EDGE"), (16, 68, "LABEL"), (-69, 82, "M"*20+"EDGE")]
    for x, y, text in texts:
        model.add_text(text, height=5, dxfattribs={"color": 1}).set_placement((x, y))
    if layout != "Model":
        paper = doc.layout(layout)
        paper.page_setup(size=(240, 200), units="mm")
        vp = paper.add_viewport(center=(50, 50), size=(96, 96), view_center_point=(50, 50), view_height=96)
        vp.dxf.id = vp.dxf.status = 2
    doc.saveas(path)
    return {s: (x, y) for x, y, s in texts}, line.dxf.handle


def blue_ctb(path):
    body = (b'aci_table_available=TRUE\nplot_style{\n 0{\n  name="Color_1\n'
            b'  color=-1040187137\n  mode_color=-1040187137\n'
            b'  color_policy=1\n  screen=100\n }\n}\n')
    compressed = zlib.compress(body)
    path.write_bytes(b"PIAFILEVERSION_2.0,CTBVER1,compress\r\npmzlibcodec"
                     + struct.pack("<III", zlib.adler32(compressed), len(body), len(compressed))
                     + compressed)
    return path


def patch_at(pixels, project, x, y, radius=2):
    u, v = np.rint(project(x, y)).astype(int)
    return pixels[v-radius:v+radius+1, u-radius:u+radius+1]


def check_ink(pixels, project):
    def ink(x, y, radius=2):
        return patch_at(pixels, project, x, y, radius).min() < 235

    for x in range(5, 95, 10):
        assert ink(x+3, 10)
        assert not ink(x+8, 10)
    assert ink(15, 20) and ink(85, 20)
    assert not ink(42, 20) and not ink(58, 20)
    assert ink(50, 20)
    assert not ink(10, 30) and not ink(10, 35)
    assert ink(10, 40)
    for y in (54, 68, 82):
        u, v = np.rint(project(4, y+6)).astype(int)
        right, bottom = np.rint(project(45, y)).astype(int)
        assert np.count_nonzero(pixels[v:bottom, u:right].min(axis=2) < 225) > 12, y


@pytest.mark.parametrize("layout", ["Model", "Layout1"])
def test_shared_render_window(tmp_path, layout):
    path = tmp_path / "window.dxf"
    texts, handle = sheet(path, layout)
    before = run("measure", path, layout)
    bbox = [0, 0, 100, 100]

    def render(ext, *args):
        return run("render", path, layout, "-o", path.with_suffix(ext),
                   "--bbox", "0,0,100,100", *args)

    for size in (640, 1000):
        labels = tmp_path / "labels.json"
        meta = render(".png", "--max-px", str(size), "--labels-json", labels)
        assert meta["bbox"] == bbox
        assert meta["text_drawn"] == len(texts)
        with Image.open(path.with_suffix(".png")) as image:
            assert image.size == (size, size)
            pixels = np.asarray(image.convert("RGB"))

        def project(x, y, *, meta=meta):
            delta = np.array([x, y]) - meta["scene_anchor"]
            return meta["pixel_anchor"] + np.array(meta["pixel_basis"]) @ delta

        check_ink(pixels, project)
        rows = json.loads(labels.read_bytes())["labels"]
        assert {r["text"] for r in rows} == set(texts)
        for row in rows:
            assert row["world_xy"] == pytest.approx(texts[row["text"]])
            x, y, u, v = row["pixel_bbox"]
            assert 0 <= x < u <= size and 0 <= y < v <= size
            assert pixels[int(y):int(v), int(x):int(u)].min() < 225
            if layout == "Layout1":
                assert x >= project(2, 2)[0] - 1

    assert render(".svg", "--max-px", "1000")["bbox"] == bbox
    nodes = ET.parse(path.with_suffix(".svg")).findall(".//{http://www.w3.org/2000/svg}text")
    assert {node.text for node in nodes} == set(texts)
    for node in nodes:
        assert [float(node.get(k)) for k in ("x", "y")] == pytest.approx(
            project(*texts[node.text]), abs=.02)
    page_meta, = render(".pdf")["pages"]
    assert page_meta["bbox"] == bbox and page_meta["text_drawn"] == len(texts)
    with pymupdf.open(path.with_suffix(".pdf")) as pdf:
        page = pdf[0]
        width, height = page.rect.width, page.rect.height
        assert (width, height) == pytest.approx((page_meta["width_pt"], page_meta["height_pt"]))
        scale = (height - 44) / 100

        def point(x, y):
            return np.array([width/2 + (x-50)*scale, height-22-y*scale])

        pixmap = page.get_pixmap()
        pdf_pixels = np.frombuffer(pixmap.samples, np.uint8).reshape(pixmap.height, pixmap.width, 3)
        check_ink(pdf_pixels, point)
        spans = [s for b in page.get_text("dict")["blocks"] for line in b.get("lines", [])
                 for s in line["spans"]]
        title, = [s for s in spans if s["text"] == "LABEL"]
        assert title["origin"] == pytest.approx(point(16, 68), abs=.02)
        assert sum(s["text"].endswith("EDGE") for s in spans) == 2
    missing = tmp_path / "absent.ttf"
    ctb = blue_ctb(tmp_path / "blue.ctb")
    for ext, original, mapping in [(".png", pixels, project), (".pdf", pdf_pixels, point)]:
        for style in [(), ("--ctb", ctb)]:
            render(ext, "--font", missing, "--max-px", "1000", *style)
            if ext == ".png":
                with Image.open(path.with_suffix(ext)) as image:
                    actual = np.asarray(image.convert("RGB"))
            else:
                with pymupdf.open(path.with_suffix(ext)) as pdf:
                    pix = pdf[0].get_pixmap()
                    actual = np.frombuffer(pix.samples, np.uint8).reshape(pix.height, pix.width, 3)
            if not style:
                assert np.array_equal(original, actual)
                continue
            check_ink(actual, mapping)
            for image, channel in [(original, 0), (actual, 2)]:
                rgb = patch_at(image, mapping, 15, 20).min(axis=(0, 1)).astype(int)
                assert rgb[channel] > rgb[2-channel] + 20, rgb

    if layout == "Model":
        entity, = run("query", path, layout, "--source", handle)["entities"]
        out = tmp_path / "isolated.png"
        result = run("render", path, layout, "--source", entity["source_ref"], "-o", out)
        assert result["entity"] == entity
        view = result["render"]
        assert view["scope"] == "isolated_model_geometry"

        def isolated(x, y):
            delta = np.array([x, y]) - view["scene_anchor"]
            return view["pixel_anchor"] + np.array(view["pixel_basis"]) @ delta

        with Image.open(out) as image:
            for x in (42, 58):
                assert patch_at(pixels, project, x, 20).min() >= 235
                assert patch_at(np.asarray(image.convert("RGB")), isolated, x, 20).min() < 235
    assert before == run("measure", path, layout)


def test_nested_array_skip_reasons(tmp_path, monkeypatch):
    from collections import Counter
    from ezdxf.xclip import XClip

    doc = ezdxf.new("R2010")
    doc.layers.add("OFF").off()
    leaf = doc.blocks.new("LEAF")
    off = leaf.add_line((1, 1), (2, 2), dxfattribs={"layer": "OFF"})
    hidden = leaf.add_line((1, 2), (2, 3), dxfattribs={"invisible": 1})
    template = leaf.add_attdef("FIELD", (1, 1))
    outside = leaf.add_line((30, 1), (40, 1))
    leaf.add_line((0, 0), (10, 10))
    parent = doc.blocks.new("PARENT")
    child = parent.add_blockref("LEAF", (0, 0))
    XClip(child).set_block_clipping_path([(-1, -1), (12, 12)])
    attr = child.add_attrib("FIELD", "HIDDEN", (2, 2), dxfattribs={"invisible": 1})
    grid = doc.modelspace().add_blockref("PARENT", (0, 0))
    grid.grid(size=(1, 2), spacing=(20, 20))
    path = tmp_path / "grid.dxf"
    doc.saveas(path)
    for verb, node in [("query", "scene.skip"), ("render", "render.skip")]:
        log = tmp_path / f"{verb}.jsonl"
        monkeypatch.setenv("CADPEEK_TRACE_JSONL", str(log))
        args = ["-o", tmp_path / "grid.png"] if verb == "render" else []
        result = run(verb, path, "Model", *args)
        if verb == "render":
            assert result["text_drawn"] == 0
        else:
            assert all(e.get("text") != "HIDDEN" for e in result["entities"])
        skips = [e["data"] for e in map(json.loads, log.read_text().splitlines()) if e["node"] == node]
        expected = [(off, "layer_hidden"), (hidden, "entity_hidden"),
                    (template, "attribute_definition"), (attr, "attribute_hidden")]
        if verb == "query":
            expected.append((outside, "xclip_bounds"))
        assert Counter((e["handle"], tuple(e["path"]), e["reason"]) for e in skips) == Counter(
            (item.dxf.handle, (f"{grid.dxf.handle}[0,{col}]", child.dxf.handle), reason)
            for col in range(2) for item, reason in expected
        )


def test_tilted_wipeout_elevation(tmp_path):
    doc = ezdxf.new("R2010")
    model = doc.modelspace()
    model.add_line((5, 25), (95, 25), dxfattribs={"color": 1})
    model.add_line((5, 55), (95, 55), dxfattribs={"color": 1})
    block = doc.blocks.new("MASK")
    mask = block.add_wipeout([(-60, -75), (-40, -75), (-40, -62.5), (-60, -62.5)])
    mask.dxf.insert = mask.dxf.insert.replace(z=-50)
    model.add_blockref("MASK", (0, 0), dxfattribs={"extrusion": (0, 0.6, 0.8)})
    path = tmp_path / "mask.dxf"
    doc.saveas(path)
    # In this OCS, world y = -0.8 * y + 0.6 * z.
    row, = run("query", path, "Model", "--source", mask.dxf.handle)["entities"]
    assert row["bbox"] == pytest.approx([40, 20, 60, 30])
    out = tmp_path / "mask.png"
    meta = run("render", path, "Model", "-o", out, "--bbox", "0,0,100,100", "--max-px", "640")
    with Image.open(out) as img:
        pixels = np.asarray(img.convert("RGB"))

    def project(x, y):
        delta = np.array([x, y]) - meta["scene_anchor"]
        return meta["pixel_anchor"] + np.array(meta["pixel_basis"]) @ delta

    assert patch_at(pixels, project, 50, 25).min() >= 235
    assert patch_at(pixels, project, 50, 55).min() < 235
    assert patch_at(pixels, project, 15, 25).min() < 235


def nested_clip(path, depth):
    from ezdxf.xclip import XClip

    doc = ezdxf.new("R2010", units=4)
    block = doc.blocks.new("leaf")
    line = block.add_line((5, 50), (95, 50), dxfattribs={"color": 1})
    for i in range(depth):
        parent = doc.modelspace() if i == depth-1 else doc.blocks.new(f"L{i}")
        ref = parent.add_blockref(block.name, (0, 0))
        left = 40 if i == depth-1 else 0
        XClip(ref).set_block_clipping_path([(left, 0), (100, 100)])
        block = parent
    doc.modelspace().add_line((0, 0), (100, 0), dxfattribs={"color": 3})
    doc.modelspace().add_line((0, 100), (100, 100), dxfattribs={"color": 3})
    doc.saveas(path)
    return line.dxf.handle


def test_nested_clip_matches_shallow_render(tmp_path):
    baseline = {}
    for depth in (2, 18, 64):
        path = tmp_path / f"nested{depth}.dxf"
        handle = nested_clip(path, depth)
        entity, = run("query", path, "Model", "--source", handle)["entities"]
        assert entity["xclip_count"] == depth
        result = run("measure", path, "Model", "--source", entity["source_ref"])
        assert result["xclip"]["length_xy"] == pytest.approx(55)
        for fmt in ("png", "pdf", "tiles"):
            dest = path.with_suffix("." + fmt)
            options = (["--tiles", "--max-zoom", "0", "--tile-size", "512"]
                       if fmt == "tiles" else ["--bbox", "0,0,100,100"])
            run("render", path, "Model", "-o", dest, *options)
            if fmt == "pdf":
                with pymupdf.open(dest) as pdf:
                    pix = pdf[0].get_pixmap()
                    rgb = np.frombuffer(pix.samples, np.uint8).reshape(pix.height, pix.width, 3)
            else:
                if fmt == "tiles":
                    dest, = dest.rglob("*.png")
                with Image.open(dest) as image:
                    rgba = np.asarray(image.convert("RGBA"))
                    rgb = np.where(rgba[:, :, 3:] > 20, rgba[:, :, :3], 255)
            red = rgb[:, :, 0].astype(int) - rgb[:, :, 1] > 20
            cols = np.where(red)[1]
            assert len(cols) and cols.min() > rgb.shape[1] * .38
            assert cols.max() > rgb.shape[1] * .78
            assert np.array_equal(baseline.setdefault(fmt, red), red), (fmt, depth)


def test_ctb_recolors_shaded_3d_solids(tmp_path):
    """#1759: the 3D Z-buffer pass resolves 3DSOLID colors through the same CTB as 2D fills."""
    from ezdxf.acis import api as acis_api
    from ezdxf.render import forms

    def cube(x):
        mesh = forms.cube(center=True).scale(40, 40, 10).translate(x, 50, 0)
        return [acis_api.body_from_mesh(mesh)]

    doc = ezdxf.new("R2010")
    model = doc.modelspace()
    direct = model.add_3dsolid(dxfattribs={"color": 1})
    acis_api.export_dxf(direct, cube(25))
    block = doc.blocks.new("RED_BOX")
    nested = block.add_3dsolid(dxfattribs={"color": 0})
    acis_api.export_dxf(nested, cube(0))
    model.add_blockref("RED_BOX", (75, 0), dxfattribs={"color": 1})
    model.add_lwpolyline([(0, 0), (100, 0), (100, 100), (0, 100)], close=True,
                         dxfattribs={"color": 7})
    path = tmp_path / "ctb_3d.dxf"
    doc.saveas(path)
    ctb = blue_ctb(tmp_path / "blue.ctb")

    def halves(*style):
        out = tmp_path / f"out{len(style)}.png"
        run("render", path, "Model", "--theme", "light", "--bbox", "0,0,100,100",
            "-o", out, *style)
        with Image.open(out) as image:
            px = np.asarray(image.convert("RGB")).astype(int)
        mid = px.shape[1] // 2
        return px[:, :mid], px[:, mid:]

    def count(px, hue):
        other = [c for c in range(3) if c != hue]
        return int(((px[..., hue] > 60) & (px[..., hue] > px[..., other[0]] + 40)
                    & (px[..., hue] > px[..., other[1]] + 40)).sum())

    for half in halves():
        assert count(half, 0) > 500
    for half in halves("--ctb", ctb):
        assert count(half, 0) == 0
        assert count(half, 2) > 500
