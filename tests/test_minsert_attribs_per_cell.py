"""Issue #1371: a MINSERT shows its attached ATTRIBs in every grid cell.

AutoCAD (and ezdxf ``Insert.multi_insert``) moves the ATTRIBs that the DXF stores once for
cell (0, 0) by each cell's row/column offset, which follows the INSERT rotation but not its
scale. ``--instances`` already reports the ATTRIB on every cell; query, inspect, labels-json,
SVG, PDF and the drawing extents must show the same set instead of silently keeping cell (0, 0).
"""
import json
import math
import shutil
import subprocess

import common
import pytest

ezdxf = pytest.importorskip("ezdxf")

ROWS, COLS, ROW_SP, COL_SP = 2, 3, 20.0, 30.0


def run(*args):
    proc = subprocess.run([common.cad_bin(), *args], capture_output=True, text=True, timeout=25, check=False)
    assert proc.returncode == 0, proc.stderr[-2000:]
    return proc.stdout


def build(path, *, rows=ROWS, cols=COLS, rotation=0.0, scale=1.0, invisible=False, origin=(0.0, 0.0),
          attmode=None):
    doc = ezdxf.new("R2018", units=4)
    if attmode is not None:
        doc.header["$ATTMODE"] = attmode
    blk = doc.blocks.new("FIXTURE")
    blk.add_circle((0, 0), 3)
    blk.add_attdef("NO", (5, 0), dxfattribs={"height": 2.5})
    ref = doc.modelspace().add_blockref(
        "FIXTURE", origin, dxfattribs={"rotation": rotation, "xscale": scale, "yscale": scale}
    )
    ref.add_auto_attribs({"NO": "L-01"})
    if invisible:
        ref.attribs[0].is_invisible = True
    if rows > 1 or cols > 1:
        ref.grid(size=(rows, cols), spacing=(ROW_SP, COL_SP))
    doc.saveas(path)
    return [
        (round(a.dxf.insert.x, 6), round(a.dxf.insert.y, 6))
        for v in ref.multi_insert()
        for a in v.attribs
        if not a.is_invisible
    ]


def attrib_rows(path):
    ents = json.loads(run("query", path, "--type", "ATTRIB", "--limit", "0", "--json"))["entities"]
    return [e for e in ents if e.get("text") == "L-01"]


def anchors(rows):
    return sorted((round(e["bbox"][0], 6), round(e["bbox"][1], 6)) for e in rows)


@pytest.fixture()
def grid(tmp_path):
    path = str(tmp_path / "grid.dxf")
    return path, build(path)


def test_query_reports_one_attrib_per_cell_matching_instances(grid):
    path, expected = grid
    assert sorted(expected) == sorted((5.0 + COL_SP * c, ROW_SP * r) for r in range(ROWS) for c in range(COLS))
    inst = json.loads(run("query", path, "--instances", "--json"))["instances"]
    with_attr = [i for i in inst if i["attribs"].get("NO") == "L-01"]
    rows = attrib_rows(path)
    assert len(with_attr) == len(rows) == ROWS * COLS
    assert anchors(rows) == sorted(expected)
    assert len({tuple(e["insert_handle_path"]) for e in rows}) == ROWS * COLS


def test_inspect_texts_show_every_cell(grid):
    path, expected = grid
    ins = json.loads(run("inspect", path, "--json"))["inspect"]
    got = sorted((round(t["x"], 6), round(t["y"], 6)) for t in ins["texts"] if t["text"] == "L-01")
    assert got == sorted(expected)


def test_render_outputs_draw_every_cell_and_extents_cover_them(grid, tmp_path):
    path, expected = grid
    svg = tmp_path / "out.svg"
    labels = tmp_path / "labels.json"
    run("render", path, "-o", str(svg), "--json")
    assert svg.read_text(encoding="utf-8").count(">L-01<") == ROWS * COLS
    run("render", path, "-o", str(tmp_path / "out.png"), "--labels-json", str(labels), "--json")
    data = json.loads(labels.read_text(encoding="utf-8"))
    hits = [lb for lb in data["labels"] if lb["text"] == "L-01"]
    assert sorted((round(lb["world_xy"][0], 6), round(lb["world_xy"][1], 6)) for lb in hits) == sorted(expected)
    # The last cell's ATTRIB starts at x=65, outside every circle (x <= 63): extents include it.
    assert data["cad_bbox"][2] > max(x for x, _ in expected)
    if shutil.which("pdftotext"):
        pdf = tmp_path / "out.pdf"
        run("render", path, "-o", str(pdf), "--json")
        text = subprocess.run(["pdftotext", str(pdf), "-"], capture_output=True, text=True, check=True).stdout
        assert text.count("L-01") == ROWS * COLS


def test_offsets_follow_rotation_but_not_scale(tmp_path):
    path = str(tmp_path / "rot.dxf")
    expected = build(path, rotation=90.0, scale=2.0, origin=(100.0, 50.0))
    # R(90) * (30 c, 20 r) = (-20 r, 30 c) from the cell (0, 0) ATTRIB at (100, 60); scale 2 must not stretch it.
    want = sorted((round(100.0 - 20.0 * r, 6), round(60.0 + 30.0 * c, 6)) for r in range(ROWS) for c in range(COLS))
    assert sorted(expected) == want
    # inspect reports each text by its insertion point: exactly where ezdxf puts every cell's copy.
    ins = json.loads(run("inspect", path, "--json"))["inspect"]
    anchors_seen = sorted((round(t["x"], 6), round(t["y"], 6)) for t in ins["texts"] if t["text"] == "L-01")
    assert anchors_seen == want
    # query reports boxes: the 90 degree text grows by its scaled height (2.5 * 2) towards -x from
    # the anchor, and cell (r, c) is cell (0, 0) moved by exactly the rotated, unscaled offset.
    rows = attrib_rows(path)
    assert len(rows) == ROWS * COLS
    by_cell = {e["insert_handle_path"][-1].rsplit("[", 1)[1].rstrip("]"): e["bbox"] for e in rows}
    assert sorted(by_cell) == sorted(f"{r},{c}" for r in range(ROWS) for c in range(COLS))
    first = by_cell["0,0"]
    assert math.isclose(first[2], 100.0, abs_tol=1e-6) and math.isclose(first[1], 60.0, abs_tol=1e-6)
    assert math.isclose(first[2] - first[0], 5.0, abs_tol=1e-6)
    for r in range(ROWS):
        for c in range(COLS):
            box = by_cell[f"{r},{c}"]
            dx, dy = -ROW_SP * r, COL_SP * c
            for k, d in enumerate((dx, dy, dx, dy)):
                assert math.isclose(box[k], first[k] + d, abs_tol=1e-6), (r, c, box, first)


def test_plain_insert_keeps_a_single_attrib(tmp_path):
    path = str(tmp_path / "single.dxf")
    expected = build(path, rows=1, cols=1)
    rows = attrib_rows(path)
    assert anchors(rows) == expected == [(5.0, 0.0)]
    svg = tmp_path / "single.svg"
    run("render", path, "-o", str(svg), "--json")
    assert svg.read_text(encoding="utf-8").count(">L-01<") == 1


def test_invisible_attrib_stays_hidden_in_every_cell(tmp_path):
    path = str(tmp_path / "hidden.dxf")
    assert build(path, invisible=True) == []
    assert attrib_rows(path) == []
    svg = tmp_path / "hidden.svg"
    run("render", path, "-o", str(svg), "--json")
    assert ">L-01<" not in svg.read_text(encoding="utf-8")


@pytest.mark.parametrize(
    ("attmode", "invisible", "shown"),
    [(2, True, ROWS * COLS), (1, True, 0), (0, False, 0), (1, False, ROWS * COLS)],
)
def test_attmode_decides_every_cell_copy_and_the_extents(tmp_path, attmode, invisible, shown):
    # $ATTMODE overrides the ATTRIB flag for every cell's copy alike: ON shows a flagged-invisible
    # ATTRIB in all cells, OFF hides even a visible one, and the extents follow what is drawn.
    path = str(tmp_path / "attmode.dxf")
    build(path, invisible=invisible, attmode=attmode)
    assert len(attrib_rows(path)) == shown
    svg = tmp_path / "attmode.svg"
    out = json.loads(run("render", path, "-o", str(svg), "--no-rotate", "--json"))
    assert svg.read_text(encoding="utf-8").count(">L-01<") == shown
    # The last cell's ATTRIB starts at x = 65, right of every circle (x <= 63).
    assert (out["bbox"][2] > 65.0) == bool(shown), out["bbox"]


def _far_attrib_viewport(path, target_x):
    # One row of 10 cells 1000 apart; each cell's ATTRIB sits 500 right of its tiny body, and the
    # only viewport looks at a 100 x 100 window around `target_x`.
    doc = ezdxf.new("R2018", units=4)
    doc.blocks.new("FIXTURE").add_line((-1, 0), (1, 0))
    ref = doc.modelspace().add_blockref("FIXTURE", (0, 0))
    ref.add_attrib("NO", "L-01", (500, 0), dxfattribs={"height": 2.5})
    ref.grid(size=(1, 10), spacing=(1000, 1000))
    vp = doc.layouts.get("Layout1").add_viewport(
        center=(100, 100), size=(100, 100), view_center_point=(0, 0), view_height=100
    )
    vp.dxf.view_target_point = (target_x, 0, 0)
    doc.saveas(path)


@pytest.mark.parametrize(("target_x", "shown"), [(9500.0, 1), (4500.0, 1), (9000.0, 0), (20000.0, 0)])
def test_paper_viewport_on_a_far_cell_attrib_draws_exactly_that_copy(tmp_path, target_x, shown):
    # Cell 9 shows its ATTRIB at x = 9500, beyond every cell body (x <= 9001): the MINSERT's
    # viewport bounds must cover every cell's copy instead of only cell (0, 0)'s at x = 500.
    path = str(tmp_path / "far_vp.dxf")
    _far_attrib_viewport(path, target_x)
    svg = tmp_path / "far_vp.svg"
    run("render", path, "--layout", "Layout1", "-o", str(svg), "--json")
    assert svg.read_text(encoding="utf-8").count(">L-01<") == shown
    if shutil.which("pdftotext"):
        pdf = tmp_path / "far_vp.pdf"
        run("render", path, "--layout", "Layout1", "-o", str(pdf), "--json")
        text = subprocess.run(["pdftotext", str(pdf), "-"], capture_output=True, text=True, check=True).stdout
        assert text.count("L-01") == shown


def test_window_query_keeps_far_attribs_of_pruned_grid_cells(tmp_path):
    # 10 x 10 = 100 cells takes the windowed cell pruning path; each cell's ATTRIB sits 500
    # units away from its circle, so only the ATTRIB bounds can admit the cell into the window.
    path = str(tmp_path / "far.dxf")
    doc = ezdxf.new("R2018", units=4)
    blk = doc.blocks.new("FIXTURE")
    blk.add_circle((0, 0), 1)
    blk.add_attdef("NO", (500, 0), dxfattribs={"height": 2.5})
    ref = doc.modelspace().add_blockref("FIXTURE", (0, 0))
    ref.add_auto_attribs({"NO": "L-01"})
    ref.grid(size=(10, 10), spacing=(ROW_SP, COL_SP))
    doc.saveas(path)
    full = attrib_rows(path)
    assert len(full) == 100
    x, y = 500.0 + COL_SP * 9, ROW_SP * 9
    page = json.loads(run("query", path, "--type", "ATTRIB", "--bbox", f"{x - 1},{y - 1},{x + 1},{y + 1}",
                          "--limit", "0", "--json"))
    assert not page["degraded"]
    hits = [e for e in page["entities"] if e.get("text") == "L-01"]
    assert anchors(hits) == [(x, y)]
    assert hits[0]["insert_handle_path"][-1].endswith("[9,9]")
