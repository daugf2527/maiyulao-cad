"""Issue #1728: SVG must honour the RASTERIMAGE IMAGECLIP boundary and count the <image>."""

from __future__ import annotations

import json
import os
import re
import struct
import subprocess
import zlib
from pathlib import Path

import ezdxf
import pytest


REPO_ROOT = Path(__file__).resolve().parent.parent

SHOW_IMAGE = 1
USE_CLIPPING_BOUNDARY = 4


def _cad_bin() -> str:
    env_bin = os.environ.get("MAIYULAO_CAD_BIN") or os.environ.get("CAD_BIN")
    if env_bin and Path(env_bin).is_file():
        return env_bin
    for rel in (
        "rust/cadpeek_rs/target/debug/maiyulao-cad",
        "rust/cadpeek_rs/target/release/maiyulao-cad",
    ):
        cand = REPO_ROOT / rel
        if cand.is_file():
            return str(cand)
    pytest.skip("maiyulao-cad binary not built")


def _write_red_png(path: Path, side: int) -> None:
    def chunk(tag: bytes, data: bytes) -> bytes:
        crc = zlib.crc32(tag + data) & 0xFFFFFFFF
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", crc)

    rows = b"".join(b"\x00" + b"\xff\x00\x00" * side for _ in range(side))
    ihdr = struct.pack(">IIBBBBB", side, side, 8, 2, 0, 0, 0)
    path.write_bytes(
        b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b"")
    )


def _clipped_image_dxf(tmp: Path, *, clip: bool, border: bool) -> Path:
    _write_red_png(tmp / "red.png", 100)
    doc = ezdxf.new("R2010")
    idef = doc.add_image_def("red.png", size_in_pixel=(100, 100))
    msp = doc.modelspace()
    img = msp.add_image(idef, insert=(0, 0), size_in_units=(100, 100))
    img.dxf.flags = SHOW_IMAGE
    if clip:
        # Keep only a 20x20 pixel corner (4% of the image).
        img.set_boundary_path([(0, 80), (20, 100)])
        img.dxf.flags |= USE_CLIPPING_BOUNDARY
        img.dxf.clipping = 1
    if border:
        msp.add_lwpolyline([(0, 0), (100, 0), (100, 100), (0, 100)], close=True)
    dxf = tmp / f"img_c{int(clip)}_b{int(border)}.dxf"
    doc.saveas(dxf)
    return dxf


def _render_svg(dxf: Path) -> tuple[str, dict]:
    out = dxf.with_suffix(".svg")
    proc = subprocess.run(
        [_cad_bin(), "render", str(dxf), "-o", str(out), "--json"],
        capture_output=True,
        text=True,
        check=False,
        timeout=120,
    )
    assert proc.returncode == 0, proc.stderr
    return out.read_text(encoding="utf-8"), json.loads(proc.stdout)


def _image_tags(svg: str) -> list[str]:
    return re.findall(r"<image\b[^>]*>", svg)


def _path_extent(d: str) -> tuple[float, float]:
    xs: list[float] = []
    ys: list[float] = []
    x = y = 0.0
    for cmd, args in re.findall(r"([MLHVZ])([^MLHVZ]*)", d):
        vals = [float(v) for v in re.findall(r"-?\d+(?:\.\d+)?", args)]
        if cmd in "ML":
            x, y = vals[0], vals[1]
        elif cmd == "H":
            x = vals[0]
        elif cmd == "V":
            y = vals[0]
        else:
            continue
        xs.append(x)
        ys.append(y)
    return max(xs) - min(xs), max(ys) - min(ys)


def test_imageclip_boundary_becomes_svg_clip_path(tmp_path: Path):
    dxf = _clipped_image_dxf(tmp_path, clip=True, border=True)
    svg, meta = _render_svg(dxf)
    tags = _image_tags(svg)
    assert len(tags) == 1, meta
    # clip-path must wrap <image> in a <g> so userSpaceOnUse clip coords are not transformed by
    # the image's own matrix(...) (SVG 2 §15.3).
    assert "clip-path=" not in tags[0], tags[0][:200]
    wrapper = re.search(r'<g[^>]*clip-path="url\(#([^)"]+)\)"[^>]*>\s*<image\b[^>]*/>\s*</g>', svg)
    assert wrapper, svg[:600]
    clip_def = re.search(rf'<clipPath id="{re.escape(wrapper.group(1))}"[^>]*><path [^>]*d="([^"]+)"', svg)
    assert clip_def, "image clip-path must reference a <clipPath> in <defs>"
    # The clip keeps a 20x20 corner of a 100x100 image: ~4% of the drawn image area.
    clip_w, clip_h = _path_extent(clip_def.group(1))
    a, ky, kx, d = (float(v) for v in re.search(r"matrix\(([^)]+)\)", tags[0]).group(1).split()[:4])
    img_w = abs(a) * 100.0 + abs(kx) * 100.0
    img_h = abs(ky) * 100.0 + abs(d) * 100.0
    ratio = (clip_w * clip_h) / (img_w * img_h)
    assert 0.02 < ratio < 0.08, (ratio, clip_def.group(1), tags[0][:160])
    assert meta.get("degraded") is False, meta


def test_nested_xclip_and_imageclip_use_nested_g_wrappers(tmp_path: Path):
    from ezdxf.xclip import XClip

    _write_red_png(tmp_path / "red.png", 100)
    doc = ezdxf.new("R2010")
    blk = doc.blocks.new("IMG_BLK")
    idef = doc.add_image_def("red.png", size_in_pixel=(100, 100))
    img = blk.add_image(idef, insert=(0, 0), size_in_units=(100, 100))
    img.dxf.flags = SHOW_IMAGE | USE_CLIPPING_BOUNDARY
    img.set_boundary_path([(10, 10), (90, 90)])
    img.dxf.clipping = 1
    ins = doc.modelspace().add_blockref("IMG_BLK", (0, 0))
    XClip(ins).set_block_clipping_path([(0, 0), (50, 0), (50, 100), (0, 100)])
    doc.modelspace().add_lwpolyline([(0, 0), (100, 0), (100, 100), (0, 100)], close=True)
    dxf = tmp_path / "nested_xclip_imageclip.dxf"
    doc.saveas(dxf)
    svg, meta = _render_svg(dxf)
    assert len(_image_tags(svg)) == 1, meta
    nested = re.search(
        r'<g clip-path="url\(#([^)"]+)\)"><g clip-path="url\(#([^)"]+)\)"><image\b[^>]*/></g></g>',
        svg,
    )
    assert nested, svg[:900]
    outer_id, inner_id = nested.group(1), nested.group(2)
    assert outer_id != inner_id
    outer_def = re.search(rf'<clipPath id="{re.escape(outer_id)}"[^>]*><path [^>]*d="([^"]+)"', svg)
    inner_def = re.search(rf'<clipPath id="{re.escape(inner_id)}"([^>]*)><path [^>]*d="([^"]+)"', svg)
    assert outer_def, svg[:900]
    assert inner_def and "clip-path=" not in inner_def.group(1), svg[:900]


def test_unclipped_image_keeps_no_image_clip(tmp_path: Path):
    svg, meta = _render_svg(_clipped_image_dxf(tmp_path, clip=False, border=True))
    tags = _image_tags(svg)
    assert len(tags) == 1, meta
    assert "clip-path=" not in tags[0]


def test_image_only_svg_counts_the_image(tmp_path: Path):
    svg, meta = _render_svg(_clipped_image_dxf(tmp_path, clip=False, border=False))
    assert len(_image_tags(svg)) == 1, meta
    assert meta["elements_written"] >= 1, meta


def _image_bounds_fixture(tmp: Path, mode: str, *, png: bool = True) -> Path:
    if png:
        _write_red_png(tmp / "red.png", 100)
    doc = ezdxf.new("R2010")
    idef = doc.add_image_def("red.png", size_in_pixel=(100, 100))
    space = doc.blocks.new("PHOTO") if mode == "rotated" else doc.modelspace()
    img = space.add_image(idef, insert=(0, 0), size_in_units=(100, 100))
    # Top-down pixel centres. The triangle occupies (10,20), (40,20), (10,60).
    if mode in ("polygon", "rotated"):
        img.set_boundary_path([(9.5, 79.5), (39.5, 79.5), (9.5, 39.5)])
    else:
        img.set_boundary_path([(0, 80), (20, 100)])
    img.dxf.flags = SHOW_IMAGE if mode == "no_flag" else SHOW_IMAGE | USE_CLIPPING_BOUNDARY
    img.dxf.clipping = int(mode != "off")
    img.dxf.clip_mode = int(mode == "inverted")
    if mode == "rotated":
        doc.modelspace().add_blockref("PHOTO", (100, 200), dxfattribs={"rotation": 45})
    dxf = tmp / f"image_{mode}.dxf"
    doc.saveas(dxf)
    return dxf


def _image_json(dxf: Path, verb: str, *args: str) -> dict:
    result = subprocess.run(
        [_cad_bin(), verb, str(dxf), *args, "--json"],
        capture_output=True, text=True, check=True, timeout=60,
    )
    return json.loads(result.stdout)


_IMAGECLIP_BOUNDS = [
    # Rows 80..100 of a 100-row image: row 100 does not exist, so the frame stops at y=0.
    ("rect", [0.5, 0, 20.5, 19.5]),
    ("polygon", [10, 20, 40, 60]),
    # Project the three vertices, not the four corners of their unrotated box.
    ("rotated", [100 - 25 * 2**0.5, 200 + 15 * 2**0.5, 100 + 10 * 2**0.5, 200 + 35 * 2**0.5]),
    ("inverted", [0, 0, 100, 100]),
    ("off", [0, 0, 100, 100]),
    ("no_flag", [0, 0, 100, 100]),
]


@pytest.mark.parametrize("mode,expected", _IMAGECLIP_BOUNDS)
def test_imageclip_scene_and_auto_frame(tmp_path: Path, mode: str, expected: list[float]):
    dxf = _image_bounds_fixture(tmp_path, mode)
    rows = _image_json(dxf, "query")["entities"]
    image, = (row for row in rows if row["etype"] == "IMAGE")
    assert image["bbox"] == pytest.approx(expected)
    bounds = _image_json(dxf, "inspect")["inspect"]["bbox"]
    frame = [bounds[key] for key in ("xmin", "ymin", "xmax", "ymax")]
    svg, meta = _render_svg(dxf)
    assert meta["bbox"] == frame
    # inspect and render round the frame outwards to hundredths at this scale.
    assert frame == pytest.approx(expected, abs=0.01)
    if mode in ("rect", "polygon", "rotated"):
        clip = re.search(r'<clipPath [^>]*><path [^>]*d="([^"]+)"', svg)
        assert clip
        matrix = re.search(r"matrix\(([^)]+)\)", _image_tags(svg)[0])
        assert matrix
        a, b = (float(v) for v in matrix.group(1).split()[:2])
        scale = (a * a + b * b) ** 0.5
        # The clipPath keeps the raw IMAGECLIP; only its intersection with the image is drawn.
        extent = [20, 20] if mode == "rect" else [expected[2] - expected[0], expected[3] - expected[1]]
        # SVG path positions are serialized to hundredths of a pixel.
        assert _path_extent(clip.group(1)) == pytest.approx([v * scale for v in extent], abs=0.02)
    if mode == "rect":
        assert _image_json(dxf, "query", "--bbox", "70,70,95,95")["total"] == 0
        assert _image_json(dxf, "query", "--bbox", "2,2,8,8")["total"] == 1


def _svg_path_points(svg: str) -> list[tuple[float, float]]:
    points: list[tuple[float, float]] = []
    for d in re.findall(r'<path [^>]*\bd="([^"]+)"', svg):
        x = y = 0.0
        for cmd, args in re.findall(r"([MLHVZ])([^MLHVZ]*)", d):
            vals = [float(v) for v in re.findall(r"-?\d+(?:\.\d+)?", args)]
            if cmd in "ML":
                x, y = vals[0], vals[1]
            elif cmd == "H":
                x = vals[0]
            elif cmd == "V":
                y = vals[0]
            else:
                continue
            points.append((x, y))
    return points


@pytest.mark.parametrize("mode,expected", _IMAGECLIP_BOUNDS)
def test_missing_image_placeholder_stays_inside_the_clipped_frame(
    tmp_path: Path, mode: str, expected: list[float]
):
    # red.png is not written: the renderer falls back to the dashed frame and its cross.
    dxf = _image_bounds_fixture(tmp_path, mode, png=False)
    rows = _image_json(dxf, "query")["entities"]
    image, = (row for row in rows if row["etype"] == "IMAGE")
    assert image["bbox"] == pytest.approx(expected)
    svg, meta = _render_svg(dxf)
    assert not _image_tags(svg), meta
    assert "IMAGE" in meta["unsupported_kinds"], meta
    assert meta["bbox"] == pytest.approx(expected, abs=0.01)
    points = _svg_path_points(svg)
    assert points, svg[:600]
    # Auto-framing uses meta["bbox"]; every placeholder vertex must land inside that frame.
    w, h = meta["width"], meta["height"]
    slack = 1.0  # SVG positions are serialized to hundredths; allow a pixel for stroke rounding.
    assert all(-slack <= x <= w + slack and -slack <= y <= h + slack for x, y in points), (
        meta["bbox"], [p for p in points if not (0 <= p[0] <= w and 0 <= p[1] <= h)][:8]
    )
    if mode == "rect":
        assert _image_json(dxf, "query", "--bbox", "70,70,95,95")["total"] == 0
        assert _image_json(dxf, "query", "--bbox", "2,2,8,8")["total"] == 1
