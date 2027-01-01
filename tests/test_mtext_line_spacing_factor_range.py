"""An MTEXT line spacing factor outside AutoCAD's 0.25 to 4 lays out at the nearest valid one.

A damaged file can store any number in DXF 44. A huge factor used to step lines so far
apart that the drawing extents blew up and the whole sheet shrank to a sliver; a tiny
positive one stacked every line on the same baseline. Both now lay out as the range's
ends, the same rule the MULTILEADER note uses (#1353).
"""

import os
from pathlib import Path
import re
import subprocess

import pytest

ezdxf = pytest.importorskip("ezdxf")

REPO = Path(__file__).resolve().parents[1]
LINES = ("A", "B", "C")


def _binary():
    configured = os.environ.get("MAIYULAO_CAD_BIN")
    if configured:
        return str(Path(configured).resolve())
    target = REPO / "rust" / "cadpeek_rs" / "target"
    for profile in ("debug", "release"):
        name = "maiyulao-cad.exe" if os.name == "nt" else "maiyulao-cad"
        native = target / profile / name
        if native.is_file():
            return str(native)
    pytest.skip("Build the CLI or set MAIYULAO_CAD_BIN")


def _render_steps(tmp_path, factors):
    """Baseline steps of one three-line MTEXT per factor, all drawn on one sheet."""
    doc = ezdxf.new("R2018")
    msp = doc.modelspace()
    # ezdxf clamps the factor on write, so each note gets a unique valid stand-in that
    # the stored text then swaps for the raw value a damaged file would carry.
    stand_ins = [3.0 + 0.0625 * (i + 1) for i in range(len(factors))]
    for i, (factor, stand_in) in enumerate(zip(factors, stand_ins)):
        tag = f"N{i}"
        value = "\\P".join(f"{tag}{line}" for line in LINES)
        m = msp.add_mtext(value, dxfattribs={"char_height": 5.0, "insert": (60.0 * i, 0.0)})
        m.dxf.line_spacing_factor = stand_in
    src = tmp_path / "base.dxf"
    doc.saveas(src)
    text = src.read_text()
    for factor, stand_in in zip(factors, stand_ins):
        code = f"\n 44\n{stand_in!r}\n"
        assert text.count(code) == 1, code
        text = text.replace(code, f"\n 44\n{factor!r}\n")
    src.write_text(text)
    svg = tmp_path / "out.svg"
    out = subprocess.run(
        [_binary(), "render", str(src), "-o", str(svg), "--json"],
        capture_output=True,
        text=True,
        timeout=120,
        check=False,
    )
    assert out.returncode == 0, out.stderr
    pat = re.compile(r'<text x="([^"]+)" y="([^"]+)"[^>]*>([^<]*)</text>')
    ys = {m.group(3): float(m.group(2)) for m in pat.finditer(svg.read_text())}
    missing = [f"N{i}{line}" for i in range(len(factors)) for line in LINES if f"N{i}{line}" not in ys]
    assert not missing, f"lines lost off the sheet {missing}; drawn {sorted(ys)}"
    steps = []
    for i in range(len(factors)):
        y = [ys[f"N{i}{line}"] for line in LINES]
        assert y[1] - y[0] == pytest.approx(y[2] - y[1], abs=0.05), (i, y)
        steps.append(y[1] - y[0])
    return steps


def test_huge_and_tiny_factors_lay_out_at_the_range_ends(tmp_path):
    four, huge, quarter, tiny, one, bad = _render_steps(
        tmp_path, [4.0, 1e300, 0.25, 1e-300, 1.0, -2.0]
    )
    # Positive: the valid ends keep their own pitch, four times and a quarter of 1.
    assert four == pytest.approx(4.0 * one, rel=1e-2)
    assert quarter == pytest.approx(0.25 * one, rel=1e-2)
    # A damaged huge factor draws at 4, not at an overflowing pitch.
    assert huge == pytest.approx(four, abs=0.05)
    # A tiny positive factor draws at 0.25, so its lines do not fall onto one baseline.
    assert tiny == pytest.approx(quarter, abs=0.05)
    assert tiny > 0
    # Negative: a factor that is no positive number still draws at the default 1.
    assert bad == pytest.approx(one, abs=0.05)
