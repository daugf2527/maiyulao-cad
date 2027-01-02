"""Issue #1715: SVG must not fail open on a non-inverted XCLIP/VPCLIP that lies beyond the
viewport margin, nor drop the parent VIEWPORT clip of a clip nested inside it."""

from __future__ import annotations

import os
import re
import subprocess
from pathlib import Path

import ezdxf
import pytest
from ezdxf.xclip import XClip


REPO_ROOT = Path(__file__).resolve().parent.parent
RED_PATH = re.compile(r'<path[^>]*stroke="#ff0000"[^>]*/>', re.IGNORECASE)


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


def _render(dxf: Path, out: Path, *args: str) -> None:
    proc = subprocess.run(
        [_cad_bin(), "render", str(dxf), *args, "-o", str(out), "--json"],
        capture_output=True,
        text=True,
        check=False,
        timeout=120,
    )
    assert proc.returncode == 0, proc.stderr


def _red_px(png: Path) -> int:
    image = pytest.importorskip("PIL.Image")
    raw = image.open(png).convert("RGB").tobytes()
    return sum(1 for i in range(0, len(raw), 3) if raw[i] > 180 and raw[i + 1] < 80 and raw[i + 2] < 80)


def _model_xclip_dxf(tmp: Path) -> Path:
    doc = ezdxf.new("R2010")
    doc.blocks.new("BIGBLK").add_line((0, 50), (5000, 50), dxfattribs={"color": 1})
    msp = doc.modelspace()
    ins = msp.add_blockref("BIGBLK", (0, 0))
    XClip(ins).set_block_clipping_path([(0, 0), (100, 0), (100, 100), (0, 100)])
    msp.add_line((2050, 20), (2050, 80), dxfattribs={"color": 5})
    dxf = tmp / "xclip_ms.dxf"
    doc.saveas(dxf)
    return dxf


def _paper_xclip_dxf(tmp: Path) -> Path:
    doc = ezdxf.new("R2010")
    doc.blocks.new("IBLK").add_line((-6000, 50), (6000, 50), dxfattribs={"color": 1})
    ins = doc.modelspace().add_blockref("IBLK", (0, 0))
    XClip(ins).set_block_clipping_path([(-5000, 10), (-4990, 10), (-4990, 20), (-5000, 20)])
    psp = doc.layout("Layout1")
    psp.add_viewport(center=(50, 50), size=(100, 100), view_center_point=(50, 50), view_height=100, status=2)
    psp.add_lwpolyline([(0, 0), (200, 0), (200, 100), (0, 100)], close=True, dxfattribs={"color": 5})
    dxf = tmp / "xclip_ps.dxf"
    doc.saveas(dxf)
    return dxf


def test_offscreen_model_xclip_draws_nothing_like_png(tmp_path: Path) -> None:
    dxf = _model_xclip_dxf(tmp_path)
    _render(dxf, tmp_path / "ms.png", "--bbox", "2000,0,2100,100")
    _render(dxf, tmp_path / "ms.svg", "--bbox", "2000,0,2100,100")
    assert _red_px(tmp_path / "ms.png") == 0
    svg = (tmp_path / "ms.svg").read_text(encoding="utf-8")
    assert RED_PATH.findall(svg) == [], svg
    # The unclipped line in the same crop is still drawn.
    assert re.search(r'<path[^>]*stroke="#', svg), svg


def test_onscreen_model_xclip_still_binds_its_clip_path(tmp_path: Path) -> None:
    dxf = _model_xclip_dxf(tmp_path)
    _render(dxf, tmp_path / "ctrl.svg", "--bbox", "0,0,100,100")
    svg = (tmp_path / "ctrl.svg").read_text(encoding="utf-8")
    ids = re.findall(r'<clipPath id="(ir_clip_\d+)"', svg)
    assert len(ids) == 1, svg
    red = RED_PATH.findall(svg)
    assert red and all(f'clip-path="url(#{ids[0]})"' in p for p in red), svg


def test_offscreen_xclip_inside_viewport_keeps_the_viewport_clip(tmp_path: Path) -> None:
    dxf = _paper_xclip_dxf(tmp_path)
    _render(dxf, tmp_path / "ps.png", "--layout", "Layout1", "--bbox", "50,0,200,100")
    _render(dxf, tmp_path / "ps.svg", "--layout", "Layout1", "--bbox", "50,0,200,100")
    assert _red_px(tmp_path / "ps.png") == 0
    svg = (tmp_path / "ps.svg").read_text(encoding="utf-8")
    # Nothing of the clipped block may escape the viewport unclipped.
    assert RED_PATH.findall(svg) == [], svg
