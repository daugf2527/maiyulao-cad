"""Block tilt must project wireframe Z before removing coincident edges."""
import json
import os
from pathlib import Path
import subprocess

import pytest

ezdxf = pytest.importorskip("ezdxf")
Image = pytest.importorskip("PIL.Image")


def _binary():
    configured = os.environ.get("MAIYULAO_CAD_BIN")
    if configured:
        return configured
    target = Path(__file__).resolve().parents[1] / "rust" / "cadpeek_rs" / "target"
    for profile in ("debug", "release"):
        name = "maiyulao-cad.exe" if os.name == "nt" else "maiyulao-cad"
        native = target / profile / name
        if native.is_file():
            return str(native)
    pytest.skip("Build the CLI or set MAIYULAO_CAD_BIN")


def _add_mesh(block, kind):
    vertices = [(0, 0, 0), (20, 0, 0), (20, 0, 20), (0, 0, 20)]
    if kind == "mesh":
        mesh = block.add_mesh()
        with mesh.edit_data() as data:
            data.vertices = vertices
            data.faces = [(0, 1, 2, 3)]
    elif kind == "polyface":
        block.add_polyface().append_faces([vertices])
    else:
        mesh = block.add_polymesh(size=(2, 2))
        for index, vertex in zip(((0, 0), (0, 1), (1, 1), (1, 0)), vertices):
            mesh.set_mesh_vertex(index, vertex)


def _ink_at(image, meta, x, y):
    ax, ay = meta["scene_anchor"]
    dx, dy = x - ax, y - ay
    basis = meta["pixel_basis"]
    px, py = meta["pixel_anchor"]
    u = round(px + basis[0][0] * dx + basis[0][1] * dy)
    v = round(py + basis[1][0] * dx + basis[1][1] * dy)
    patch = image.crop((u - 3, v - 3, u + 4, v + 4))
    return any(low < 225 for low, _ in patch.getextrema())


@pytest.mark.parametrize("kind", ["mesh", "polyface", "polymesh"])
def test_tilted_insert_renders_elevated_mesh_edges(tmp_path, kind):
    binary = _binary()
    doc = ezdxf.new("R2018")
    block = doc.blocks.new("WIRE")
    _add_mesh(block, kind)
    model = doc.modelspace()
    model.add_blockref("WIRE", (0, 0, 0), dxfattribs={"extrusion": (0, 0.6, 0.8)})
    # A planar control keeps the original top view, looking down at the
    # edge-on mesh; its horizontal line should be its only visible edge.
    model.add_blockref("WIRE", (5, 0, 0))
    drawing = tmp_path / "mesh.dxf"
    doc.saveas(drawing)
    def render(stem, *args):
        out = tmp_path / f"{stem}.png"
        meta = json.loads(subprocess.check_output(
            [binary, "render", str(drawing), "--out", str(out), "--layout", "Model",
             "--no-rotate", "--max-px", "640", "--json", *args],
            timeout=30,
        ))
        assert meta["ok"]
        with Image.open(out) as rendered:
            return rendered.convert("RGB"), meta

    image, meta = render("full", "--bbox=-28,-8,32,20")
    assert _ink_at(image, meta, 15, 0)
    assert not _ink_at(image, meta, 15, 12)
    # OCS maps local +X to -X and +Z to (0, 0.6) in XY:
    # only the tilted instance is a visible 20-by-12 rectangle.
    assert _ink_at(image, meta, -10, 0)
    assert not _ink_at(image, meta, -10, 6)
    assert _ink_at(image, meta, -10, 12)
    assert _ink_at(image, meta, -20, 6)
    assert _ink_at(image, meta, 0, 6)

    # The automatic viewport and a window intersecting only the elevated
    # edge must use its projected height too, rather than a local XY bbox.
    image, meta = render("auto")
    assert meta["bbox"][3] >= 12
    assert _ink_at(image, meta, -10, 12)
    image, meta = render("top", "--bbox=-15,10,-5,14")
    assert _ink_at(image, meta, -10, 12)
