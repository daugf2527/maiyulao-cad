"""A multi-line MULTILEADER draws every line on PNG, PDF and SVG (#1353).

Each line used to share one single-line text primitive, so only the first line
reached the page. Now each line is drawn by itself, stepping down by the pitch the
query text box counts, while labels-json keeps the whole note as one label.
"""

import json
import os
from pathlib import Path
import re
import shutil
import subprocess

import pytest

ezdxf = pytest.importorskip("ezdxf")
from ezdxf.math import Vec2  # noqa: E402
from ezdxf.render import mleader  # noqa: E402

REPO = Path(__file__).resolve().parents[1]
FIXTURE = REPO / "tests/fixtures/annotations/architectural_-_annotation_scaling_and_multileaders.dwg"
LINES = ["ALPHA ONE", "BRAVO TWO", "CHARLIE THREE"]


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


def _run(*args):
    out = subprocess.run(
        [_binary(), *map(str, args)], capture_output=True, text=True, timeout=120
    )
    assert out.returncode == 0, out.stderr
    return out.stdout


def _leader(msp, text, x, spacing=None):
    b = msp.add_multileader_mtext("Standard")
    b.set_content(text, char_height=5.0, alignment=mleader.TextAlignment.left)
    b.add_leader_line(mleader.ConnectionSide.left, [Vec2(x, 0)])
    b.build(insert=Vec2(x + 40, 30))
    if spacing is not None:
        # The leader's own MTEXT line spacing factor (context DXF 45).
        b.multileader.context.mtext.line_spacing_factor = spacing


@pytest.fixture()
def drawing(tmp_path):
    doc = ezdxf.new("R2018", setup=True)
    msp = doc.modelspace()
    _leader(msp, "\\P".join(LINES), 0)
    _leader(msp, "SOLO NOTE", 100)
    p = tmp_path / "mleader_lines.dxf"
    doc.saveas(p)
    return p


def _svg_texts(path):
    pat = re.compile(r'<text x="([-\d.]+)" y="([-\d.]+)" font-size="([-\d.]+)"[^>]*>([^<]*)</text>')
    return {m.group(4): tuple(map(float, m.group(1, 2, 3))) for m in pat.finditer(path.read_text())}


def test_svg_draws_every_line_down_the_note(drawing, tmp_path):
    svg = tmp_path / "out.svg"
    _run("render", drawing, "-o", svg, "--json")
    texts = _svg_texts(svg)
    missing = [line for line in LINES if line not in texts]
    assert not missing, f"lost lines {missing}; drawn {sorted(texts)}"
    assert not any("\n" in t for t in texts), "a drawn text holds one line"

    (x1, y1, fs), (x2, y2, _), (x3, y3, _) = (texts[line] for line in LINES)
    # Top-left corner: same left edge, top to bottom in reading order, even pitch.
    assert x1 == pytest.approx(x2, abs=0.05) == pytest.approx(x3, abs=0.05)
    assert y1 < y2 < y3
    assert (y2 - y1) == pytest.approx(y3 - y2, rel=1e-3)
    assert (y2 - y1) > fs, "lines must not overprint each other"

    # Negative: the first line stays where a one-line note on the same corner sits.
    solo = texts["SOLO NOTE"]
    assert y1 == pytest.approx(solo[1], abs=0.05)
    assert sum(1 for t in texts if t.startswith("SOLO")) == 1


def test_labels_json_keeps_one_label_with_the_whole_note(drawing, tmp_path):
    png = tmp_path / "out.png"
    labels = tmp_path / "labels.json"
    _run("render", drawing, "-o", png, "--labels-json", labels, "--json")
    rows = [r for r in json.loads(labels.read_text())["labels"] if r["etype"] == "MULTILEADER"]
    by_text = {r["text"]: r for r in rows}
    assert sorted(by_text) == sorted(["\n".join(LINES), "SOLO NOTE"]), rows
    multi, solo = by_text["\n".join(LINES)], by_text["SOLO NOTE"]
    # The label still points at the note's own text point, not at a later line.
    assert multi["world_xy"][1] == pytest.approx(solo["world_xy"][1], abs=1e-6)
    tall = lambda r: r["pixel_bbox"][3] - r["pixel_bbox"][1]  # noqa: E731
    # The merged box spans all three lines; the single line keeps one line's height.
    assert tall(multi) > 2.0 * tall(solo)
    assert multi["pixel_bbox"][1] == pytest.approx(solo["pixel_bbox"][1], abs=1.0)


def test_line_pitch_follows_the_leader_line_spacing_factor(tmp_path):
    doc = ezdxf.new("R2018", setup=True)
    msp = doc.modelspace()
    single = ["ONE A", "ONE B", "ONE C"]
    double = ["TWO A", "TWO B", "TWO C"]
    _leader(msp, "\\P".join(single), 0, spacing=1.0)
    _leader(msp, "\\P".join(double), 200, spacing=2.0)
    src = tmp_path / "mleader_spacing.dxf"
    doc.saveas(src)
    svg = tmp_path / "spacing.svg"
    _run("render", src, "-o", svg, "--json")
    texts = _svg_texts(svg)
    missing = [line for line in single + double if line not in texts]
    assert not missing, f"lost lines {missing}; drawn {sorted(texts)}"
    ys = lambda lines: [texts[line][1] for line in lines]  # noqa: E731
    one, two = ys(single), ys(double)
    step_one, step_two = one[1] - one[0], two[1] - two[0]
    assert step_one > 0 and step_two > 0, (one, two)
    assert one[2] - one[1] == pytest.approx(step_one, rel=1e-3)
    assert two[2] - two[1] == pytest.approx(step_two, rel=1e-3)
    # Twice the factor is twice the pitch, as for an MTEXT entity.
    assert step_two == pytest.approx(2.0 * step_one, rel=1e-3)
    # Negative: the factor moves later lines only; the first stays on the top-left point.
    assert two[0] == pytest.approx(one[0], abs=0.05)


def test_line_pitch_holds_an_out_of_range_factor_to_autocad_limits(tmp_path):
    doc = ezdxf.new("R2018", setup=True)
    msp = doc.modelspace()
    notes = {
        "four": 4.0,
        "huge": 1e300,
        "quarter": 0.25,
        "tiny": 1e-300,
    }
    for i, (tag, spacing) in enumerate(notes.items()):
        _leader(msp, "\\P".join(f"{tag.upper()} {c}" for c in "ABC"), 200 * i, spacing=spacing)
    src = tmp_path / "mleader_spacing_range.dxf"
    doc.saveas(src)
    # A damaged file's raw factors reach the reader as stored (context DXF 45).
    assert "\n 45\n1e+300\n" in src.read_text()
    svg = tmp_path / "spacing_range.svg"
    _run("render", src, "-o", svg, "--json")
    texts = _svg_texts(svg)
    lines = {tag: [f"{tag.upper()} {c}" for c in "ABC"] for tag in notes}
    missing = [line for group in lines.values() for line in group if line not in texts]
    assert not missing, f"lost lines {missing}; drawn {sorted(texts)}"
    step = {tag: texts[group[1]][1] - texts[group[0]][1] for tag, group in lines.items()}
    # A huge factor steps like the largest valid one, not by an overflowing distance.
    assert step["huge"] == pytest.approx(step["four"], abs=0.05)
    # A tiny positive factor steps like the smallest valid one; lines stay apart.
    assert step["tiny"] == pytest.approx(step["quarter"], abs=0.05)
    assert step["tiny"] > 0
    # Positive: the valid ends keep their own ratio of 16.
    assert step["four"] == pytest.approx(16.0 * step["quarter"], rel=1e-2)


@pytest.mark.skipif(not shutil.which("pdftotext"), reason="pdftotext not installed")
def test_real_drawing_pdf_keeps_every_multileader_line(tmp_path):
    rows = json.loads(
        _run("query", FIXTURE, "--layout", "Model", "--type", "MULTILEADER", "--json")
    )["entities"]
    multi = [r for r in rows if r.get("text") and "\n" in r["text"]]
    assert multi, "the fixture carries multi-line leaders"
    pdf = tmp_path / "model.pdf"
    _run("render", FIXTURE, "--layout", "Model", "-o", pdf, "--json")
    page = subprocess.run(
        ["pdftotext", "-raw", str(pdf), "-"], capture_output=True, text=True, timeout=60, check=True
    ).stdout
    norm = lambda s: re.sub(r"\s+", "", s).upper()  # noqa: E731
    flat = norm(page)
    lost = [
        f'{r["handle_hex"]}: {line!r}'
        for r in multi
        for line in r["text"].split("\n")
        if line.strip() and norm(line) not in flat
    ]
    assert not lost, lost
