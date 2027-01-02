"""Complex linetype text sits where AutoCAD puts it (#1362).

AutoCAD's "About Text in Custom Linetypes": in
``A,.5,-.2,["GAS",STANDARD,S=.1,X=-.1,Y=-.05],-.25`` the text belongs to the ``-.2`` gap, its origin is that gap's *end* plus ``X``/``Y``, and the text is
laid out from its lower-left baseline corner. So every ``GAS`` starts at ``0.5 + 0.2 - 0.1 = 0.6``
into its cycle, inside the ``0.5..0.95`` gap, with the line through its middle (baseline at -0.05).
``U=`` turns text on a right-to-left line half a revolution about its box, so it keeps the gap.
"""

import os
import re
import subprocess
from pathlib import Path

import ezdxf
import pytest
from ezdxf.lldxf.types import DXFTag

REPO = Path(__file__).resolve().parents[1]
DASH, GAP1, GAP2, X_OFF, Y_OFF, SIZE = 0.5, 0.2, 0.25, -0.1, -0.05, 0.1
CYCLE = DASH + GAP1 + GAP2
LENGTH = 5 * CYCLE
REVERSED_Y = 1.0


def cad_bin() -> str:
    env_bin = os.environ.get("MAIYULAO_CAD_BIN") or os.environ.get("CAD_BIN")
    if env_bin:
        return env_bin
    root = REPO / "rust/cadpeek_rs/target"
    return str(max(root.glob("*/maiyulao-cad"), key=lambda p: p.stat().st_mtime_ns))


# Group code 74 of an LTYPE element: 2 = text, 8 = upright (`U=`). ezdxf writes `U=` as `R=`.
TEXT_FLAG, UPRIGHT_FLAG = 2, 8


def add_gas_linetype(doc, name: str, upright: bool) -> None:
    rot = "U" if upright else "R"
    pattern = f'A,{DASH},-{GAP1},["GAS",STANDARD,S={SIZE},{rot}=0.0,X={X_OFF},Y={Y_OFF}],-{GAP2}'
    doc.linetypes.add(name, pattern=pattern, description=name, length=CYCLE)
    if upright:
        tags = doc.linetypes.get(name).pattern_tags.tags
        for i, tag in enumerate(tags):
            if tag.code == 74 and tag.value == TEXT_FLAG:
                tags[i] = DXFTag(74, TEXT_FLAG | UPRIGHT_FLAG)


def render_svg(tmp_path: Path, reversed_upright: bool) -> str:
    doc = ezdxf.new("R2010", setup=False)
    doc.header["$LTSCALE"] = 1.0
    doc.header["$CELTSCALE"] = 1.0
    add_gas_linetype(doc, "GAS_LINE", upright=False)
    add_gas_linetype(doc, "GAS_UP", upright=True)
    msp = doc.modelspace()
    msp.add_line((0, 0), (LENGTH, 0), dxfattribs={"linetype": "GAS_LINE"})
    reversed_lt = "GAS_UP" if reversed_upright else "GAS_LINE"
    msp.add_line((LENGTH, REVERSED_Y), (0, REVERSED_Y), dxfattribs={"linetype": reversed_lt})
    dxf = tmp_path / "gas.dxf"
    svg = tmp_path / "gas.svg"
    doc.saveas(dxf)
    proc = subprocess.run(
        [cad_bin(), "render", str(dxf), "--format", "svg", "-o", str(svg)],
        capture_output=True,
        text=True,
        timeout=60,
    )
    assert proc.returncode == 0, proc.stderr
    return svg.read_text(encoding="utf-8")


def dash_rows(svg: str) -> dict[float, list[tuple[float, float]]]:
    rows: dict[float, list[tuple[float, float]]] = {}
    for d in re.findall(r'<path d="([^"]+)"', svg):
        for x0, y, x1 in re.findall(r"M([-\d.]+) ([-\d.]+)H([-\d.]+)", d):
            rows.setdefault(float(y), []).append(tuple(sorted((float(x0), float(x1)))))
    return {y: sorted(segs) for y, segs in rows.items()}


def gas_texts(svg: str) -> list[dict[str, str]]:
    out = []
    for attrs in re.findall(r"<text ([^>]*)>GAS</text>", svg):
        out.append(dict(re.findall(r'([\w:-]+)="([^"]*)"', attrs)))
    return out


@pytest.mark.parametrize("reversed_upright", [False, True])
def test_gas_text_fills_its_gap_and_straddles_the_line(tmp_path, reversed_upright):
    svg = render_svg(tmp_path, reversed_upright)
    rows = dash_rows(svg)
    assert len(rows) == 2, rows
    y_fwd = max(rows)  # world y=0 is lower on screen than world y=1
    y_rev = min(rows)
    # Dash ends are snapped to the pixel grid, so measure across the whole row.
    first, last = rows[y_fwd][0], rows[y_fwd][-1]
    assert len(rows[y_fwd]) == 5, rows
    scale = (last[1] - first[0]) / (LENGTH - GAP1 - GAP2)  # px per drawing unit
    x_origin = first[0]
    assert abs((y_fwd - y_rev) / scale - REVERSED_Y) < 0.05

    def px(x: float) -> float:
        return x_origin + x * scale

    texts = gas_texts(svg)
    assert len(texts) == 10, texts
    fwd = sorted(
        (t for t in texts if abs(float(t["y"]) - y_fwd) < abs(float(t["y"]) - y_rev)),
        key=lambda t: float(t["x"]),
    )
    rev = sorted((t for t in texts if t not in fwd), key=lambda t: float(t["x"]))
    assert len(fwd) == len(rev) == 5
    tol = 1.5  # pixel-grid snapping of the dashes the scale is read from

    for k, t in enumerate(fwd):
        # Origin at the end of the -.2 gap plus X=-.1, laid out from the baseline start.
        assert t["text-anchor"] == "start", t
        x = float(t["x"])
        width = float(t["textLength"])
        assert abs(x - px(k * CYCLE + DASH + GAP1 + X_OFF)) < tol, (k, t)
        # The whole word stays clear of both neighbouring dashes.
        assert x >= px(k * CYCLE + DASH) - tol, (k, t)
        assert x + width <= px((k + 1) * CYCLE) + tol, (k, t)
        # Baseline at Y=-.05: the line runs through the middle of the text, not over its top.
        assert abs(float(t["y"]) - (y_fwd - Y_OFF * scale)) < tol, (k, t)
        assert float(t["y"]) - float(t["font-size"]) < y_fwd

    for k, t in enumerate(reversed(rev)):
        # Cycle k of the reversed line starts at x = LENGTH - k*CYCLE and runs left.
        gap_lo = px(LENGTH - (k + 1) * CYCLE)
        gap_hi = px(LENGTH - k * CYCLE - DASH)
        x = float(t["x"])
        width = float(t["textLength"])
        if reversed_upright:
            # Turned upright about its box: the right end holds the origin, same gap.
            assert t["text-anchor"] == "end", t
            assert "transform" not in t, t
            assert abs(x - px(LENGTH - k * CYCLE - DASH - GAP1 - X_OFF)) < tol, (k, t)
            left, right = x - width, x
        else:
            assert t["text-anchor"] == "start", t
            assert "rotate(180" in t.get("transform", "") or "rotate(-180" in t.get(
                "transform", ""
            ), t
            assert abs(x - px(LENGTH - k * CYCLE - DASH - GAP1 - X_OFF)) < tol, (k, t)
            left, right = x - width, x  # drawn upside down, leftwards from the origin
        assert left >= gap_lo - tol and right <= gap_hi + tol, (k, t, gap_lo, gap_hi)
