"""``doc.dimensions()`` / ``doc.inserts()`` list what the opened layout shows (#1334).

Both read the same top-level entities as ``doc.entities()`` and ``doc.summary()``: on Model only
model-space entities, on a sheet its own paper-space entities plus each model entity once per
viewport that shows it (with ``viewport_space`` set to ``<layout>:VP<id>`` and bbox in sheet
coordinates). Entities inside block definitions (a dimension's arrowhead blocks, an INSERT nested
in a block) and those of other layouts never show.
"""
from __future__ import annotations

import json
import os
import re
import subprocess
from pathlib import Path

import pytest

ezdxf = pytest.importorskip("ezdxf")

REPO = Path(__file__).resolve().parents[1]
BIN = os.environ.get("MAIYULAO_CAD_BIN", str(REPO / "rust/cadpeek_rs/target/ci/maiyulao-cad"))
REAL = REPO / "tests/fixtures/annotations/architectural_-_annotation_scaling_and_multileaders.dwg"
SHEET = "SECTIONS AND DETAILS"
VP_SPACE = re.compile(r":VP(\d+)$")

pytestmark = pytest.mark.skipif(not Path(BIN).is_file(), reason="maiyulao-cad CLI not built")


def _eval(workspace: Path, code: str):
    proc = subprocess.run(
        [BIN, "eval", "--workspace", str(workspace), "--code", code],
        capture_output=True,
        text=True,
        timeout=120,
    )
    assert proc.returncode == 0, proc.stderr[-2000:] or proc.stdout[-2000:]
    out = json.loads(proc.stdout)
    assert out.get("ok") is True, out
    return out["result"]


LISTING = """
const d = cad.open(%s, { layout: %s, auto_rotate: false });
const raw = d.rawEntities({ type: ["DIMENSION", "INSERT"], limit: 100000 })
  .filter((r) => !r.layer_hidden);
return {
  dims: d.dimensions(),
  inserts: d.inserts(),
  raw_dims: raw.filter((r) => r.type === "DIMENSION").map((r) => r.handle),
  raw_inserts: raw.filter((r) => r.type === "INSERT").map((r) => r.handle),
  viewports: d.viewports(),
};
"""


def _listing(workspace: Path, name: str, layout: str):
    return _eval(workspace, LISTING % (json.dumps(name), json.dumps(layout)))


def _inside(bbox, rect, tol=1e-6):
    return (
        bbox[0] >= rect[0] - tol
        and bbox[1] >= rect[1] - tol
        and bbox[2] <= rect[2] + tol
        and bbox[3] <= rect[3] + tol
    )


def _intersects(bbox, rect, tol=1e-6):
    return not (
        bbox[2] < rect[0] - tol
        or bbox[0] > rect[2] + tol
        or bbox[3] < rect[1] - tol
        or bbox[1] > rect[3] + tol
    )


@pytest.fixture(scope="module")
def synthetic(tmp_path_factory):
    """Model: dimension A (in the sheet viewport), dimension B (outside it), MARK, and NEST
    whose definition nests a MARK. Layout1: one paper dimension and a title block, no viewport.
    Layout2: one viewport onto the model around A, MARK and NEST."""
    ws = tmp_path_factory.mktemp("doc_layout_1334")
    doc = ezdxf.new("R2018", setup=True)
    mark = doc.blocks.new("MARK")
    mark.add_circle((0, 0), 10)
    nest = doc.blocks.new("NEST")
    nest.add_line((0, 0), (20, 0))
    nest.add_blockref("MARK", (20, 0))
    title = doc.blocks.new("TITLE_BLOCK")
    title.add_line((0, 0), (10, 0))

    msp = doc.modelspace()
    msp.add_line((0, 0), (1000, 0))
    dim_a = msp.add_linear_dim(base=(500, 100), p1=(0, 0), p2=(1000, 0), dimstyle="Standard")
    dim_a.render()
    dim_b = msp.add_linear_dim(base=(5500, 100), p1=(5000, 0), p2=(6000, 0), dimstyle="Standard")
    dim_b.render()
    mark_ref = msp.add_blockref("MARK", (200, -200))
    nest_ref = msp.add_blockref("NEST", (400, -200))

    ps1 = doc.layouts.get("Layout1")
    dim_p = ps1.add_linear_dim(base=(35, 30), p1=(10, 20), p2=(60, 20), dimstyle="Standard")
    dim_p.render()
    title_ref = ps1.add_blockref("TITLE_BLOCK", (5, 5))

    ps2 = doc.layouts.new("Layout2")
    ps2.add_viewport(center=(50, 50), size=(80, 60), view_center_point=(500, 50), view_height=1000)

    doc.saveas(ws / "layouts.dxf")
    handles = {
        "A": dim_a.dimension.dxf.handle.upper(),
        "B": dim_b.dimension.dxf.handle.upper(),
        "P": dim_p.dimension.dxf.handle.upper(),
        "MARK": mark_ref.dxf.handle.upper(),
        "NEST": nest_ref.dxf.handle.upper(),
        "TITLE": title_ref.dxf.handle.upper(),
    }
    return ws, handles


def test_model_lists_only_its_own_top_level_dimensions_and_inserts(synthetic):
    ws, h = synthetic
    out = _listing(ws, "layouts.dxf", "Model")
    assert sorted(d["handle"] for d in out["dims"]) == sorted([h["A"], h["B"]])
    # No paper TITLE_BLOCK, no arrowhead blocks of the dimensions, no MARK nested in NEST.
    assert sorted((i["block"], i["handle"]) for i in out["inserts"]) == sorted(
        [("MARK", h["MARK"]), ("NEST", h["NEST"])]
    )
    for row in out["dims"] + out["inserts"]:
        assert row["space"] == "model", row
        assert row["active_layout"] == "Model", row
        assert "viewport_space" not in row, row
    dim_a = next(d for d in out["dims"] if d["handle"] == h["A"])
    assert dim_a["actual_measurement"] == pytest.approx(1000.0)
    # A real extent in model coordinates, not a degenerate fallback point.
    assert dim_a["bbox"][2] - dim_a["bbox"][0] == pytest.approx(1000.0, abs=1e-6)


def test_sheet_without_viewport_shows_no_model_entity(synthetic):
    ws, h = synthetic
    out = _listing(ws, "layouts.dxf", "Layout1")
    assert [d["handle"] for d in out["dims"]] == [h["P"]]
    assert out["dims"][0]["actual_measurement"] == pytest.approx(50.0)
    assert _inside(out["dims"][0]["bbox"], [0, 0, 100, 100])
    assert [(i["block"], i["handle"]) for i in out["inserts"]] == [("TITLE_BLOCK", h["TITLE"])]
    for row in out["dims"] + out["inserts"]:
        assert row["space"] == "paper", row
        assert row["active_layout"] == "Layout1", row
        assert "viewport_space" not in row, row


def test_sheet_shows_model_entities_once_per_viewport_in_sheet_coordinates(synthetic):
    ws, h = synthetic
    out = _listing(ws, "layouts.dxf", "Layout2")
    vp_rect = [10, 20, 90, 80]
    # Dimension B lies outside the viewport, so the sheet does not show it.
    assert [d["handle"] for d in out["dims"]] == [h["A"]]
    assert sorted((i["block"], i["handle"]) for i in out["inserts"]) == sorted(
        [("MARK", h["MARK"]), ("NEST", h["NEST"])]
    )
    for row in out["dims"] + out["inserts"]:
        assert row["space"] == "paper", row
        assert row["active_layout"] == "Layout2", row
        assert VP_SPACE.search(row["viewport_space"]), row
        assert _inside(row["bbox"], vp_rect, tol=1e-3), row
    # Model measurement, sheet extent: 1000 model units drawn at 60 / 1000.
    dim_a = out["dims"][0]
    assert dim_a["actual_measurement"] == pytest.approx(1000.0)
    assert dim_a["bbox"][2] - dim_a["bbox"][0] == pytest.approx(60.0, rel=1e-6)


def test_real_drawing_model_matches_its_top_level_entities():
    if not REAL.is_file():
        pytest.skip("annotation fixture missing")
    out = _listing(REAL.parent, REAL.name, "Model")
    assert sorted(i["handle"] for i in out["inserts"]) == sorted(out["raw_inserts"])
    assert sorted(d["handle"] for d in out["dims"]) == sorted(out["raw_dims"])
    for row in out["dims"] + out["inserts"]:
        assert row["space"] == "model", row
        assert row["active_layout"] == "Model", row
        assert "viewport_space" not in row, row
    blocks = {i["block"] for i in out["inserts"]}
    assert "_ArchTick" not in blocks  # arrowheads live inside the dimension blocks
    assert "Rev" not in blocks  # revision tags are on the sheet


def test_real_sheet_rows_are_its_own_or_seen_through_a_viewport():
    if not REAL.is_file():
        pytest.skip("annotation fixture missing")
    model = _listing(REAL.parent, REAL.name, "Model")
    out = _listing(REAL.parent, REAL.name, SHEET)
    vp_rect = {vp["id"]: vp["paper_bbox"] for vp in out["viewports"]}
    model_handles = set(model["raw_dims"]) | set(model["raw_inserts"])
    own_dims, own_inserts = [], []
    for kind, rows in (("dims", out["dims"]), ("inserts", out["inserts"])):
        for row in rows:
            assert row["space"] == "paper", row
            assert row["active_layout"] == SHEET, row
            vp_space = row.get("viewport_space")
            if vp_space is None:
                assert "viewport_space" not in row, row
                (own_dims if kind == "dims" else own_inserts).append(row["handle"])
                continue
            m = VP_SPACE.search(vp_space)
            assert m is not None, row
            assert row["handle"] in model_handles, row
            assert _intersects(row["bbox"], vp_rect[int(m.group(1))]), row
    assert sorted(own_dims) == sorted(out["raw_dims"])
    assert sorted(own_inserts) == sorted(out["raw_inserts"])
    assert "_ArchTick" not in {i["block"] for i in out["inserts"]}
    # Model dimensions outside every viewport (e.g. 9EA at model (90.7, 283.6)) stay off the sheet.
    assert "9EA" not in {d["handle"] for d in out["dims"]}
