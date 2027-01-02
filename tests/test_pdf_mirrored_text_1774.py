"""PDF text under a mirrored text matrix or Form /Matrix (det(CTM * Tm) < 0) (#1774).

import-pdf and query must clip such text by its true ink (the right side of the baseline), so a
mostly visible mirrored label survives and one drawn wholly off the page or /BBox does not leak,
and the DXF keeps the mirroring as group 71 bits instead of a half turn.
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

PT_TO_MM = 25.4 / 72.0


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


def _stream(header: str, body: str) -> bytes:
    data = body.encode("ascii")
    return f"<< {header} /Length {len(data)} >>\nstream\n".encode() + data + b"\nendstream"


CATALOG = b"<< /Type /Catalog /Pages 2 0 R >>"
FONT = b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"

MIRRORED_TM = _pdf([
    CATALOG,
    b"<< /Type /Pages /Kids [4 0 R] /Count 1 >>",
    FONT,
    b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << /Font << /F1 3 0 R >> >> /Contents 5 0 R >>",
    _stream("", "q 1 w 10 10 m 190 10 l S Q\n"
                "BT /F1 12 Tf 1 0 0 -1 50 200.5 Tm (VIS_YMIR) Tj ET\n"
                "BT /F1 12 Tf 1 0 0 -1 50 -2 Tm (OUT_YMIR) Tj ET\n"
                "BT /F1 12 Tf -1 0 0 1 150 201 Tm (OUT_XMIR) Tj ET\n"
                "BT /F1 12 Tf -1 0 0 1 150 100 Tm (VIS_XMIR) Tj ET\n"
                "BT /F1 12 Tf 1 0 0 1 20 50 Tm (UPRIGHT) Tj ET\n"),
])

MIRRORED_FORM = _pdf([
    CATALOG,
    b"<< /Type /Pages /Kids [5 0 R] /Count 1 >>",
    FONT,
    _stream("/Type /XObject /Subtype /Form /BBox [0 0 200 200] /Matrix [-1 0 0 1 200 0] "
            "/Resources << /Font << /F1 3 0 R >> >>",
            "BT /F1 12 Tf 1 0 0 1 50 100 Tm (FM_MIR) Tj ET\nBT /F1 12 Tf 1 0 0 1 50 201 Tm (FM_OUT) Tj ET\n"),
    b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << /XObject << /Fm1 4 0 R >> >> /Contents 6 0 R >>",
    _stream("", "q 1 w 10 10 m 190 10 l S Q\n/Fm1 Do\n"),
])

# value -> (insertion point in pt, DXF 71 mirror bits, sign of the ink's offset from the insertion
# point along x/y or None for upright text); every survivor reads with rotation 0.
CASES = [
    ("mirrored_tm", MIRRORED_TM, {
        "UPRIGHT": ((20, 50), 0, None),
        "VIS_YMIR": ((50, 200.5), 4, (1, -1)),
        "VIS_XMIR": ((150, 100), 2, (-1, 1)),
    }),
    ("mirrored_form", MIRRORED_FORM, {"FM_MIR": ((150, 100), 2, (-1, 1))}),
]
MIDDLE = 4  # DXF 72


def _cli(cwd: Path, *args: str) -> str:
    done = subprocess.run([common.cad_bin(), *args], cwd=cwd, capture_output=True, text=True, timeout=120, check=False)
    assert done.returncode == 0, done.stderr
    return done.stdout


@pytest.mark.parametrize(("name", "pdf", "expected"), CASES, ids=[c[0] for c in CASES])
def test_mirrored_pdf_text_keeps_visible_ink_drops_off_page_ink_and_mirror_flags(tmp_path, name, pdf, expected):
    (tmp_path / f"{name}.pdf").write_bytes(pdf)
    _cli(tmp_path, "import-pdf", f"{name}.pdf", "-o", f"{name}.dxf", "--json")
    texts = {t.dxf.text: t for t in ezdxf.readfile(tmp_path / f"{name}.dxf").modelspace().query("TEXT")}
    assert sorted(texts) == sorted(expected)
    for value, ((x, y), flags, ink_side) in expected.items():
        t = texts[value]
        assert t.dxf.insert[0] == pytest.approx(x * PT_TO_MM, abs=0.02), value
        assert t.dxf.insert[1] == pytest.approx(y * PT_TO_MM, abs=0.02), value
        assert min(t.dxf.rotation % 360, 360 - t.dxf.rotation % 360) == pytest.approx(0, abs=1e-6), value
        assert t.dxf.get("text_generation_flag", 0) & 6 == flags, value
        if ink_side is None:
            assert t.dxf.get("halign", 0) == 0, value
            continue
        # Mirrored TEXT is justified at the middle of its true ink, so readers that ignore
        # group 71 still center the glyph box on the PDF's ink, on the page.
        assert t.dxf.get("halign", 0) == MIDDLE, value
        mid = t.dxf.align_point
        for k in range(2):
            off_pt = (mid[k] - t.dxf.insert[k]) / PT_TO_MM * ink_side[k]
            assert 1.0 < off_pt < 60.0, (value, tuple(mid))
            assert 0.0 < mid[k] / PT_TO_MM < 200.0, (value, tuple(mid))

    rows = json.loads(_cli(tmp_path, "query", f"{name}.pdf", "--type", "ANY_TEXT", "--json"))["entities"]
    assert sorted(r.get("text") for r in rows) == sorted(expected)
