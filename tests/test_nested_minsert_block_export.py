"""PR #1510 x #1360: a nested MINSERT exported by ``query --instances --include-blocks``.

Every grid cell becomes one replay INSERT. Each cell is the same source INSERT, so it keeps
the first-wins ``attributes`` map and, when a tag repeats, the full ordered ``attrib_entries``
list. Replaying a distinct-tag grid rebuilds every cell; replaying a repeated-tag grid is
refused instead of silently collapsing the list into one value per tag.
"""
import json
import math
import subprocess

import common
import pytest

ezdxf = pytest.importorskip("ezdxf")

REPEATED = [("NAME", "ALICE"), ("NAME", "BOB"), ("REV", "C")]
DISTINCT = [("NAME", "ALICE"), ("REV", "C")]
CELLS = [(50.0, 60.0), (100.0, 60.0), (150.0, 60.0), (50.0, 100.0), (100.0, 100.0), (150.0, 100.0)]


def cli(*args):
    return subprocess.run([common.cad_bin(), *map(str, args)], capture_output=True, text=True,
                          timeout=60)


def run(*args):
    out = cli(*args)
    assert out.returncode == 0, out.stderr
    return json.loads(out.stdout)


def drawing(path, attribs):
    doc = ezdxf.new("R2018")
    arm = doc.blocks.new("ARM")
    arm.add_line((0, 0), (10, 0))
    arm.add_attdef("NAME", (0, 2), "-", dxfattribs={"height": 1, "prompt": "Name"})
    arm.add_attdef("REV", (0, 4), "-", dxfattribs={"height": 1, "prompt": "Revision"})
    pair = doc.blocks.new("PAIR")
    grid = pair.add_blockref("ARM", (50, 60))
    grid.grid(size=(2, 3), spacing=(40, 50))
    for i, (tag, value) in enumerate(attribs):
        grid.add_attrib(tag, value, (50, 62 + 2 * i), dxfattribs={"height": 1})
    doc.modelspace().add_blockref("PAIR", (0, 0))
    doc.saveas(path)
    return path


def export(path):
    res = run("query", path, "--layout", "Model", "--no-rotate", "--instances", "--include-blocks",
              "--json")
    blocks = {b["name"]: b for b in res["blocks"]}
    assert list(blocks) == ["ARM", "PAIR"]
    return res, blocks


def replay_spec(res, blocks):
    create_blocks = []
    for b in res["blocks"]:
        ents = [{k: v for k, v in e.items() if k != "handle_hex"} for e in b["entities"]]
        ents += [{**{k: v for k, v in a.items() if k != "handle_hex"}, "type": "attdef"}
                 for a in b["attdefs"]]
        create_blocks.append({"name": b["name"], "base_point": b["base_point"], "entities": ents})
    tops = [{"type": "insert", "block": "PAIR", "at": [i["x"], i["y"]]}
            for i in res["instances"] if i["block_name"] == "PAIR"]
    assert len(tops) == 1
    return {"units": "mm", "blocks": create_blocks, "entities": tops}


def cell_points(pair):
    rows = [e for e in pair["entities"] if e["type"] == "insert"]
    assert all(e["block"] == "ARM" for e in rows)
    return sorted((round(e["at"][0], 6), round(e["at"][1], 6)) for e in rows), rows


def test_repeated_tag_minsert_cells_keep_every_attrib_and_replay_refuses_collapse(tmp_path):
    res, blocks = export(drawing(tmp_path / "rep.dxf", REPEATED))
    pair = blocks["PAIR"]
    assert pair["skipped_entity_types"] == []
    points, rows = cell_points(pair)
    assert points == sorted(CELLS)
    handles = None
    for row in rows:
        assert row["attributes"] == {"NAME": "ALICE", "REV": "C"}
        entries = row["attrib_entries"]
        assert [(e["tag"], e["value"]) for e in entries] == REPEATED
        cell_handles = [e["handle_hex"] for e in entries]
        assert len(set(cell_handles)) == len(REPEATED) and all(cell_handles)
        handles = handles or cell_handles
        assert cell_handles == handles

    spec = tmp_path / "rep.json"
    spec.write_text(json.dumps(replay_spec(res, blocks)), encoding="utf-8")
    out = cli("annotate", "--create", spec, "-o", tmp_path / "rep_rebuilt.dwg", "--json")
    assert out.returncode != 0
    assert "attrib_entries" in out.stdout + out.stderr
    assert not (tmp_path / "rep_rebuilt.dwg").exists()


def extruded_drawing(path, extrusion, columns, rotation=30):
    doc = ezdxf.new("R2018")
    doc.blocks.new("ARM").add_line((0, 0), (10, 0))
    pair = doc.blocks.new("PAIR")
    ref = pair.add_blockref("ARM", (50, 60), dxfattribs={
        "extrusion": extrusion, "rotation": rotation, "xscale": 2, "yscale": 3})
    if columns > 1:
        ref.grid(size=(1, columns), spacing=(40, 50))
    doc.modelspace().add_blockref("PAIR", (0, 0))
    doc.saveas(path)
    return path


@pytest.mark.parametrize("sign", [1, -1])
def test_single_nested_insert_takes_the_same_wcs_pose_as_a_grid_cell(tmp_path, sign):
    _, one = export(extruded_drawing(tmp_path / "one.dxf", (0, 0, sign), 1))
    _, two = export(extruded_drawing(tmp_path / "two.dxf", (0, 0, sign), 2))
    single = [e for e in one["PAIR"]["entities"] if e["type"] == "insert"]
    cells = [e for e in two["PAIR"]["entities"] if e["type"] == "insert"]
    assert one["PAIR"]["skipped_entity_types"] == []
    assert (len(single), len(cells)) == (1, 2)
    assert single[0]["at"] == pytest.approx([50 * sign, 60])
    assert single[0]["scale_x"] == pytest.approx(2 * sign)
    assert single[0]["rotation_deg"] == pytest.approx((30 * sign) % 360)
    for key in ("at", "scale_x", "scale_y", "rotation_deg"):
        assert single[0][key] == pytest.approx(cells[0][key]), key


@pytest.mark.parametrize("sign", [1, -1])
@pytest.mark.parametrize("rotation", [0, -1e-15, 1e-14])
def test_single_nested_insert_rotation_stays_in_one_half_open_turn(tmp_path, sign, rotation):
    """A mirrored copy at rotation 0 must not report -0.0, nor DWG noise a full turn of 360."""
    _, blocks = export(extruded_drawing(tmp_path / "r.dxf", (0, 0, sign), 1, rotation))
    [row] = [e for e in blocks["PAIR"]["entities"] if e["type"] == "insert"]
    deg = row["rotation_deg"]
    assert 0.0 <= deg < 360.0 and math.copysign(1.0, deg) == 1.0, deg
    if sign > 0 and rotation > 0:
        assert 0.0 < deg < 1e-12, deg
    else:
        assert deg == 0.0, deg
    assert row["scale_x"] == pytest.approx(2 * sign)


def test_tilted_single_nested_insert_is_reported_not_exported_at_its_ocs_pose(tmp_path):
    _, blocks = export(extruded_drawing(tmp_path / "tilt.dxf", (0, 0.8, 0.6), 1))
    assert [e for e in blocks["PAIR"]["entities"] if e["type"] == "insert"] == []
    assert blocks["PAIR"]["skipped_entity_types"] == ["INSERT"]


def test_distinct_tag_minsert_cells_replay_every_cell(tmp_path):
    res, blocks = export(drawing(tmp_path / "plain.dxf", DISTINCT))
    points, rows = cell_points(blocks["PAIR"])
    assert points == sorted(CELLS)
    for row in rows:
        assert row["attributes"] == {"NAME": "ALICE", "REV": "C"}
        assert "attrib_entries" not in row

    spec = tmp_path / "plain.json"
    rebuilt = tmp_path / "plain_rebuilt.dwg"
    spec.write_text(json.dumps(replay_spec(res, blocks)), encoding="utf-8")
    assert run("annotate", "--create", spec, "-o", rebuilt, "--json")["readback_verified"] is True
    _, again = export(rebuilt)
    points2, rows2 = cell_points(again["PAIR"])
    assert points2 == points
    assert all(r["attributes"] == {"NAME": "ALICE", "REV": "C"} for r in rows2)
