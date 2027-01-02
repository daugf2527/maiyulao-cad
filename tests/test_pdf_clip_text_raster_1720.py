"""PDF W / W* clips must hide glyphs and raster images the way they hide strokes (#1720).

A triangle clip's oblique edge has a bounding box that covers text drawn beside it, and an image
inside an even-odd hole is wholly hidden. import-pdf and query must drop that text, and the
hidden image must not count as a raster underlay (so the default import does not refuse the page).
"""
from __future__ import annotations

import json
import subprocess
import sys
from pathlib import Path

import ezdxf
import pytest

REPO_ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(REPO_ROOT / "scripts" / "eval"))
import common  # noqa: E402


def _pdf(objs: list[bytes]) -> bytes:
    out, offsets = bytearray(b"%PDF-1.7\n"), []
    for i, body in enumerate(objs, 1):
        offsets.append(len(out))
        out.extend(f"{i} 0 obj\n".encode() + body + b"\nendobj\n")
    xref = len(out)
    out.extend(f"xref\n0 {len(objs) + 1}\n0000000000 65535 f \n".encode())
    for off in offsets:
        out.extend(f"{off:010d} 00000 n \n".encode())
    out.extend(f"trailer\n<< /Size {len(objs) + 1} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n".encode())
    return bytes(out)


def _stream(header: str, data: bytes) -> bytes:
    return f"<< {header} /Length {len(data)} >>\nstream\n".encode() + data + b"\nendstream"


CATALOG = b"<< /Type /Catalog /Pages 2 0 R >>"
PAGES = b"<< /Type /Pages /Kids [4 0 R] /Count 1 >>"

TRIANGLE = _pdf([
    CATALOG,
    PAGES,
    b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
    b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Resources << /Font << /F1 3 0 R >> >> /Contents 5 0 R >>",
    _stream("", b"q 0 0 m 300 0 l 300 300 l h W n "
                b"1 w 20 240 m 80 240 l S BT /F1 12 Tf 20 240 Td (OUTSIDE_LEAK) Tj ET "
                b"1 w 200 40 m 260 40 l S BT /F1 12 Tf 200 60 Td (INSIDE_OK) Tj ET Q\n"),
])


def _holed(placement: bytes) -> bytes:
    return _pdf([
        CATALOG,
        PAGES,
        _stream("/Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /DeviceRGB /BitsPerComponent 8",
                bytes([255, 0, 0] * 4)),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Resources << /XObject << /Im0 3 0 R >> >> /Contents 5 0 R >>",
        _stream("", b"q 0 0 300 300 re 30 30 240 240 re W* n q " + placement + b" cm /Im0 Do Q "
                    b"1 w 5 5 m 295 5 l 295 25 l 5 25 l h S Q\n"),
    ])


def _run(cwd: Path, *args: str) -> subprocess.CompletedProcess[str]:
    return subprocess.run([common.cad_bin(), *args], cwd=cwd, capture_output=True, text=True, timeout=120, check=False)


def test_text_outside_an_oblique_clip_edge_does_not_leak(tmp_path):
    (tmp_path / "tri.pdf").write_bytes(TRIANGLE)
    done = _run(tmp_path, "import-pdf", "tri.pdf", "-o", "tri.dxf", "--mode", "visual", "--json")
    assert done.returncode == 0, done.stderr
    msp = ezdxf.readfile(tmp_path / "tri.dxf").modelspace()
    assert sorted(t.dxf.text for t in msp.query("TEXT")) == ["INSIDE_OK"]
    assert len(msp.query("LINE")) == 1

    done = _run(tmp_path, "query", "tri.pdf", "--type", "ANY_TEXT", "--json")
    assert done.returncode == 0, done.stderr
    assert [r.get("text") for r in json.loads(done.stdout)["entities"]] == ["INSIDE_OK"]


def test_image_inside_an_even_odd_hole_is_not_a_raster_underlay(tmp_path):
    (tmp_path / "hole.pdf").write_bytes(_holed(b"220 0 0 220 40 40"))
    done = _run(tmp_path, "import-pdf", "hole.pdf", "-o", "hole.dxf", "--json")
    assert done.returncode == 0, done.stderr
    report = json.loads(done.stdout)
    assert report["raster_images"] == 0
    assert report["raster_coverage_ratio"] == 0.0
    assert report["has_raster_underlay"] is False
    assert report["approximate_clips"] == 0
    assert not ezdxf.readfile(tmp_path / "hole.dxf").modelspace().query("IMAGE")


def test_partly_visible_image_counts_only_its_visible_area(tmp_path):
    # [10, 50]^2 overlaps the hole's corner [30, 50]^2: 40^2 - 20^2 of the 300 x 300 page is visible.
    (tmp_path / "corner.pdf").write_bytes(_holed(b"40 0 0 40 10 10"))
    done = _run(tmp_path, "import-pdf", "corner.pdf", "-o", "corner.dxf", "--json")
    assert done.returncode == 0, done.stderr
    report = json.loads(done.stdout)
    assert report["raster_images"] == 1
    assert report["raster_coverage_ratio"] == pytest.approx((40 * 40 - 20 * 20) / (300 * 300), abs=1e-6)
    assert report["has_raster_underlay"] is False
