"""Issue #1087: IMAGE group code 70 bit 1 (SHOW_IMAGE) must gate raster output in PNG/SVG/PDF."""

from __future__ import annotations

import json
import os
import struct
import subprocess
import zlib
from pathlib import Path

import ezdxf
import pytest


REPO_ROOT = Path(__file__).resolve().parent.parent

SHOW_IMAGE = 1
SHOW_NOT_ALIGNED = 2
USE_CLIPPING_BOUNDARY = 4
TRANSPARENCY_ON = 8
OTHER_BITS = SHOW_NOT_ALIGNED | USE_CLIPPING_BOUNDARY | TRANSPARENCY_ON

# (world units per image edge, pixels per edge): micro, ordinary and mega drawing scales.
SCALES = [(1e-4, 4), (10.0, 10), (1e7, 8)]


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


def _image_dxf(
    tmp: Path, flags: int, *, size: float = 10.0, side: int = 10, nested: bool = False, missing: bool = False
) -> Path:
    name = "missing.png" if missing else f"red_{side}.png"
    if not missing:
        _write_red_png(tmp / name, side)
    doc = ezdxf.new("R2010")
    idef = doc.add_image_def(name, size_in_pixel=(side, side))
    msp = doc.modelspace()
    if nested:
        inner = doc.blocks.new("IMG_INNER")
        inner.add_image(idef, insert=(0, 0), size_in_units=(size, size)).dxf.flags = flags
        outer = doc.blocks.new("IMG_OUTER")
        outer.add_blockref("IMG_INNER", (size * 0.1, 0), dxfattribs={"xscale": 0.5, "yscale": 0.5})
        msp.add_blockref("IMG_OUTER", (0, 0), dxfattribs={"rotation": 30})
    else:
        msp.add_image(idef, insert=(0, 0), size_in_units=(size, size)).dxf.flags = flags
    msp.add_line((-size / 2, -size / 2), (size * 1.5, size * 1.5))
    tag = f"f{flags}_s{size:g}_{'n' if nested else 'm'}{'_x' if missing else ''}"
    dxf = tmp / f"img_{tag}.dxf"
    doc.saveas(dxf)
    return dxf


def _render(dxf: Path, ext: str) -> tuple[Path, dict]:
    out = dxf.with_suffix(f".{ext}")
    proc = subprocess.run(
        [_cad_bin(), "render", str(dxf), "-o", str(out), "--json"],
        capture_output=True,
        text=True,
        check=False,
        timeout=120,
    )
    assert proc.returncode == 0, proc.stderr
    return out, json.loads(proc.stdout)


def _svg_images(dxf: Path) -> tuple[int, dict]:
    out, meta = _render(dxf, "svg")
    return out.read_text(encoding="utf-8").count("<image"), meta


@pytest.mark.parametrize(("size", "side"), SCALES)
@pytest.mark.parametrize("nested", [False, True])
def test_hidden_image_emits_no_raster_and_shown_image_still_does(tmp_path: Path, size: float, side: int, nested: bool):
    hidden, hidden_meta = _svg_images(_image_dxf(tmp_path, OTHER_BITS, size=size, side=side, nested=nested))
    shown, shown_meta = _svg_images(_image_dxf(tmp_path, SHOW_IMAGE | OTHER_BITS, size=size, side=side, nested=nested))
    assert (hidden, shown) == (0, 1), (hidden_meta, shown_meta)
    for meta in (hidden_meta, shown_meta):
        assert "IMAGE" not in meta.get("unsupported_kinds", []), meta
        assert meta.get("degraded") is False, meta


@pytest.mark.parametrize("flags", [0, SHOW_NOT_ALIGNED, TRANSPARENCY_ON, OTHER_BITS])
def test_every_flag_combination_without_show_bit_is_hidden(tmp_path: Path, flags: int):
    hidden, meta = _svg_images(_image_dxf(tmp_path, flags))
    assert hidden == 0, meta
    shown, meta = _svg_images(_image_dxf(tmp_path, flags | SHOW_IMAGE))
    assert shown == 1, meta


def test_hidden_image_has_no_pixels_in_png_and_no_xobject_in_pdf(tmp_path: Path):
    from PIL import Image

    counts = {}
    for flags in (OTHER_BITS, SHOW_IMAGE | OTHER_BITS):
        dxf = _image_dxf(tmp_path, flags)
        png, _ = _render(dxf, "png")
        with Image.open(png) as im:
            raw = im.convert("RGB").tobytes()
        red = sum(1 for i in range(0, len(raw), 3) if raw[i] > 200 and raw[i + 1] < 60 and raw[i + 2] < 60)
        pdf, _ = _render(dxf, "pdf")
        listing = subprocess.run(["pdfimages", "-list", str(pdf)], capture_output=True, text=True, check=False)
        if listing.returncode != 0:
            pytest.skip("pdfimages (poppler-utils) unavailable")
        counts[flags] = (red, len(listing.stdout.splitlines()[2:]))
    hidden_red, hidden_pdf_images = counts[OTHER_BITS]
    shown_red, shown_pdf_images = counts[SHOW_IMAGE | OTHER_BITS]
    assert (hidden_red, hidden_pdf_images) == (0, 0), counts
    assert shown_red > 0 and shown_pdf_images == 1, counts


def test_hidden_unresolved_image_draws_no_placeholder_and_is_not_degraded(tmp_path: Path):
    out, meta = _render(_image_dxf(tmp_path, OTHER_BITS, missing=True), "svg")
    svg = out.read_text(encoding="utf-8")
    assert "[IMAGE:" not in svg and "stroke-dasharray" not in svg, meta
    assert "IMAGE" not in meta.get("unsupported_kinds", []), meta
    assert meta.get("degraded") is False, meta

    out, meta = _render(_image_dxf(tmp_path, SHOW_IMAGE | OTHER_BITS, missing=True), "svg")
    assert "stroke-dasharray" in out.read_text(encoding="utf-8"), meta
    assert "IMAGE" in meta.get("unsupported_kinds", []), meta