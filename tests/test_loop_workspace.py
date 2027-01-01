"""Admission must depend on the network that can form faces, not just row count."""
import json

import pytest
from test_layer_contracts import _mcp
from test_spline_conservation import cli

ezdxf = pytest.importorskip("ezdxf")


@pytest.mark.parametrize("external,nested", [(False, False), (True, False), (False, True)])
def test_mixed_grid_nested_window(tmp_path, monkeypatch, external, nested):
    doc = ezdxf.new("R2013", units=4)
    child = ezdxf.new("R2013", units=4) if external else doc
    leaf = child.blocks.new("LEAF", base_point=(3, 1))
    leaf.add_circle((4, 4), 3)
    leaf.add_text("LABEL", height=1).set_placement((15, 0))
    leaf.add_mtext("DETAIL", dxfattribs={"width": 5, "char_height": 1})
    leaf.add_hatch().paths.add_polyline_path([(0, 0), (3, 2), (7, 1)], is_closed=True)
    mid = child.blocks.new("MID")
    mid.add_blockref("LEAF", (12, 3), dxfattribs={"rotation": 23}).add_attrib("ID", "A-2", (-7, 4))
    if external:
        child.header["$INSBASE"] = (5000, 3000, 0)
        child.modelspace().add_blockref("MID", (5001, 3002))
        child.saveas(tmp_path / "base.dxf")
        doc.add_xref_def(filename="base.dxf", name="DETAIL")
    else:
        doc.blocks.new("DETAIL").add_blockref("MID", (1, 2))
    host = doc.modelspace()
    if nested:
        host.add_blockref("GROUP", (-9000, 700), dxfattribs={"rotation": 57, "xscale": -1.25})
        host = doc.blocks.new("GROUP")
    grid = host.add_blockref("DETAIL", (11, 23), dxfattribs={
        "rotation": 37, "xscale": -2, "yscale": .5})
    grid.grid((12, 14), (-120, 130))
    grid.add_attrib("NOTE", "ROOT", (8000, 10))
    path = tmp_path / "mixed.dxf"
    doc.saveas(path)
    rows = cli("query", path, "--include-points", "--limit", "0")["entities"]
    assert {r["etype"] for r in rows} >= {"ATTRIB", "TEXT", "MTEXT", "HATCH", "CIRCLE"}
    if external:
        assert any(r["source_document_id"] != 0 for r in rows)
    for option, key in (("--include-points", "entities"), ("--instances", "instances")):
        full = cli("query", path, option, "--limit", "0")[key]
        boxes = [r["bbox"] for r in rows if any(s.endswith("[9,10]") for s in r["insert_handle_path"])]
        # Four LEAF rows, the nested A-2 ATTRIB and the cell's own copy of ROOT (#1371).
        assert len(boxes) == 6
        trace = tmp_path / f"{key}.jsonl"
        with monkeypatch.context() as env:
            env.setenv("CADPEEK_TRACE_JSONL", str(trace))
            for x, y, _, _ in [*boxes, (8000, 10, 8001, 11)]:
                page = cli("query", path, option, "--limit", "0", "--bbox", f"{x},{y},{x+1},{y+1}")
                assert not page["degraded"]
                assert page[key] == [r for r in full if r["bbox"][0] <= x+1 and r["bbox"][2] >= x
                                     and r["bbox"][1] <= y+1 and r["bbox"][3] >= y]
        counts = [e["data"]["candidates"] for e in map(json.loads, trace.read_text().splitlines())
                  if e["node"] == "query.array_window"]
        if nested and key == "instances":
            assert not counts  # The outer GROUP bbox must include all nested instances.
        else:
            assert len(counts) == len(boxes) + 1 and max(counts) < 50


@pytest.mark.parametrize("angle,spacing", [(0, (9, 13)), (37, (-9, 13)), (90, (0, -13))])
def test_window_matches_full_order_and_preserves_cache(tmp_path, monkeypatch, angle, spacing):
    import cadpeek

    doc = ezdxf.new("R2013", units=4)
    block = doc.blocks.new("CELL", base_point=(7, -2))
    block.add_line((7, -2), (14, 6))
    block.add_point((18, -1))
    doc.modelspace().add_blockref("CELL", (-20, 31), dxfattribs={
        "rotation": angle, "xscale": -2, "yscale": .5}).grid((22, 25), spacing)
    path = tmp_path / "window.dxf"
    doc.saveas(path)
    all_rows = cli("query", path, "--include-points", "--limit", "0")["entities"]
    assert len(all_rows) == 1100
    x, y = all_rows[543]["points"][0]
    box = (x, y, x+27, y+29)
    coords = ",".join(map(str, box))

    def inside(row):
        a, b, c, d = row["bbox"]
        return a <= box[2] and b <= box[3] and c >= x and d >= y

    expected = list(filter(inside, all_rows))
    trace = tmp_path / "plan.ndjson"
    with monkeypatch.context() as env:
        env.setenv("CADPEEK_TRACE_JSONL", str(trace))
        page = cli("query", path, "--include-points", "--bbox", coords, "--limit", "3", "--offset", "1")
    events = [r["data"] for r in map(json.loads, trace.read_text().splitlines())
              if r["node"] == "query.array_window"]
    assert len(events) == 1 and 0 < events[0]["candidates"] < 550
    opts = {"layout": "Model", "auto_rotate": False, "include_points": True, "limit": 0}
    local = cadpeek.query(path, bbox=box, **opts)
    for result in [page, _mcp("query", path, bbox=list(box), no_rotate=True,
                              include_points=True, limit=3, offset=1)]:
        assert result["total"] == len(expected)
        assert result["entities"] == expected[1:4]
    assert local["entities"] == expected
    assert cadpeek.query(path, **opts)["entities"] == all_rows
    instances = cli("query", path, "--instances", "--limit", "0")["instances"]
    assert cli("query", path, "--instances", "--bbox", coords, "--limit", "0")["instances"] == [
        row for row in instances if inside(row)]


@pytest.mark.parametrize("instances", [False, True])
def test_grid_page_order_and_budget(tmp_path, monkeypatch, instances):
    import cadpeek

    doc = ezdxf.new("R2013", units=4)
    doc.blocks.new("DASH", base_point=(1, 3)).add_line((1, 3), (4, 7))
    m = doc.modelspace()
    # Overlapping anchors require the lexical instance-path tie breaker.
    for angle in (0, 90, 0):
        m.add_blockref("DASH", (10, 50), dxfattribs={"rotation": angle}).grid((30, 40), (0, -10))
    path = tmp_path / "rank.dxf"
    doc.saveas(path)
    key = "instances" if instances else "entities"
    flags = ["--instances"] if instances else ["--include-points"]
    full = cli("query", path, *flags, "--limit", "0")[key]
    assert len(full) == 3600
    for offset in (0, 1198, 3598, 4000):
        page = cli("query", path, *flags, "--offset", str(offset), "--limit", "5")
        assert page["total"] == len(full) and page["offset"] == min(offset, len(full))
        assert page[key] == full[offset:offset+5]
        assert page["next_offset"] == (offset+5 if offset+5 < len(full) else None)

    for ins in m:
        ins.grid((200, 200), (10, 10))
    doc.saveas(path)
    monkeypatch.setenv("CADPEEK_WORKING_SET_MB", "48")
    offset = 119998
    result = cli("query", path, *flags, "--offset", str(offset), "--limit", "2")
    assert result["total"] == 120000 and result["returned"] == 2
    assert not result["truncated"] and not result["degraded"]
    options = {"layout": "Model", "offset": offset, "limit": 2, "auto_rotate": False}
    py = (cadpeek.query(path, instances=True, **options) if instances else
          cadpeek.query(path, include_points=True, **options))
    mcp = _mcp("query", path, instances=instances, include_points=not instances,
               no_rotate=True, offset=offset, limit=2)
    assert py[key] == mcp[key] == result[key]


def test_sparse_layout_retains_intersections_and_layer_jobs(tmp_path, monkeypatch):
    doc = ezdxf.new("R2013", units=4)
    block = doc.blocks.new("DASH")
    block.add_line((0, 0), (3, 4))
    space = doc.modelspace()
    for i in range(3):
        space.add_blockref("DASH", (2000*i, 100)).grid((150, 200), (10, 10))
    # Endpoints never meet; the four interior crossings still enclose a square.
    for i in (0, 10):
        space.add_line((-1, i), (11, i), dxfattribs={"layer": "frame"})
        space.add_line((i, -1), (i, 11), dxfattribs={"layer": "frame"})
    space.add_line((5, -2), (5, 12), dxfattribs={"layer": "divider"})
    space.add_line((40, 0), (50, 0), dxfattribs={"layer": "Defpoints"})
    space.add_lwpolyline([(20, 0), (24, 0), (24, 4), (20, 4)], close=True)
    path = tmp_path / "sparse.dxf"
    doc.saveas(path)
    monkeypatch.setenv("CADPEEK_WORKING_SET_MB", "184")
    result = cli("measure", path)
    assert not result["degraded"], result["degraded_reasons"]
    assert not result["loops_incomplete"]
    assert result["total_net_area"] == 116
    assert result["total_linear_length"] == 450078
    assert result["excluded_nonplot_layers"][0]["entities"] == 1
    layers = {r["layer"].lower(): r["closed_area"] for r in result["by_layer"]}
    assert layers["frame"] == 100 and layers["divider"] == 0 and layers["0"] == 16
    loops = cli("measure", path, "--loops")
    assert sorted(r["area"] for r in loops["loops"]) == [16, 50, 50]
    assert cli("audit", path)["open_segments_processed"] == 90005
