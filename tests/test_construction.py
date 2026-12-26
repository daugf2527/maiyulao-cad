"""Exercise native construction and editable attribute ownership across entry points."""

import json

import ezdxf
import pytest
from test_edit_drawing import ROOT, mcp, run

import cadpeek

DOORS = ROOT / "examples/door-array.json"


def line(name, a, b):
    return {"type": "line", "id": name, "from": a, "to": b}


def test_foreign_dxf_renumber_and_place_from_nonzero_base(tmp_path):
    src, out = tmp_path / "external.dxf", tmp_path / "new.dxf"
    doc = ezdxf.new("R2013")
    block = doc.blocks.new(name="Door", base_point=(5, 1))
    block.add_line((5, 1), (15, 1))
    block.add_attdef("NO", insert=(8, 3), height=1, text="D1")
    original = doc.modelspace().add_blockref("Door", (0, 0))
    original.add_auto_attribs({"NO": "D1"})
    doc.saveas(src)
    r = cadpeek.query_entities(src, types=["INSERT"])
    ops = [
        {"op": "set", "handle_hex": original.dxf.handle, "attributes": {"NO": "D2"}},
        {
            "op": "add",
            "type": "insert",
            "block": "Door",
            "at": [10, 20],
            "scale": 2,
            "attributes": {"NO": "D3"},
        },
    ]
    cadpeek.edit_drawing(
        src, {"snapshot_version": r["snapshot_version"], "operations": ops}, out
    )
    a, b = ezdxf.readfile(out).modelspace()
    assert a.attribs[0].dxf.handle == original.attribs[0].dxf.handle
    assert a.attribs[0].dxf.text == "D2" and a.attribs[0].dxf.insert == (3, 2, 0)
    assert b.attribs[0].dxf.text == "D3" and b.attribs[0].dxf.insert == (16, 24, 0)


@pytest.mark.parametrize("ext", ["dxf", "dwg"])
def test_mirrored_door_gets_independent_children(tmp_path, ext):
    spec = json.loads(DOORS.read_text())
    spec["operations"] = [
        {
            "op": "mirror",
            "refs": ["seed"],
            "axis": [[1300, 0], [1300, 1]],
            "id": "copy",
        },
        {"op": "set", "ref": "copy", "attributes": {"NUMBER": "R"}},
    ]
    p = tmp_path / f"mirror.{ext}"
    r = cadpeek.create_drawing(spec, p)
    rows = cadpeek.query_entities(p, types=["INSERT"], auto_rotate=False)["instances"]
    assert r["entities_created"] == len(rows) == 2
    original, mirrored = sorted(rows, key=lambda row: row["x"])
    assert original["attribs"]["NUMBER"] == "D-01"
    assert mirrored["attribs"]["NUMBER"] == "R"
    assert mirrored["x"] == pytest.approx(2600)
    assert mirrored["scale_x"] == pytest.approx(-1)
    if ext == "dxf":
        a, b = ezdxf.readfile(p).modelspace()
        assert {x.dxf.handle for x in a.attribs}.isdisjoint(
            x.dxf.handle for x in b.attribs
        )
        assert [e.dxftype() for e in b.virtual_entities()] == ["LWPOLYLINE", "ARC"]


@pytest.mark.parametrize("ext", ["dwg", "dxf"])
def test_independent_door_numbers(tmp_path, ext):
    src, out = tmp_path / f"doors.{ext}", tmp_path / f"edited.{ext}"
    r = run("annotate", "--create", DOORS, "-o", src, "--json")
    ids = r["changes"][0]["result_handles"]
    assert len(set(ids)) == r["entities_created"] == 6
    assert ids == [e["handle_hex"] for e in r["entities"]]
    before = src.read_bytes()
    op = {"op": "set", "handle_hex": ids[4], "attributes": {"number": "D-15"}}
    edited = run(
        "annotate",
        src,
        "--edit",
        "-",
        "-o",
        out,
        "--json",
        stdin=json.dumps({"snapshot_version": r["snapshot_version"], "operations": [op]}),
    )
    assert src.read_bytes() == before
    assert edited["readback_verified"] and not edited["entities"]
    assert edited["changes"][0]["result_handles"] == [ids[4]]
    for path in (src, out):
        rows = cadpeek.query_entities(path, types=["INSERT"], auto_rotate=False)[
            "instances"
        ]
        assert len(rows) == 6
        for row in rows:
            index = ids.index(row["handle_hex"])
            number = 15 if path == out and index == 4 else index + 1
            assert row["attribs"] == {"NUMBER": f"D-{number:02}", "WIDTH": "900"}
            assert (row["x"], row["y"]) == ((index % 3) * 1500, (index // 3) * 1250)
    if ext == "dxf":
        old, new = ezdxf.readfile(src), ezdxf.readfile(out)
        assert not new.audit().errors
        assert [e.dxfattribs() for e in old.blocks["DOOR_900"]] == [
            e.dxfattribs() for e in new.blocks["DOOR_900"]
        ]
        child_ids = set()
        for h in ids:
            for attr in new.entitydb[h].attribs:
                assert attr.dxf.owner == h
                child_ids.add(attr.dxf.handle)
                expected = old.entitydb[attr.dxf.handle].dxfattribs()
                if h == ids[4] and attr.dxf.tag == "NUMBER":
                    expected["text"] = "D-15"
                assert attr.dxfattribs() == expected
        assert len(child_ids) == 12


@pytest.mark.parametrize("ext", ["dwg", "dxf"])
def test_nested_and_rotated_placements(tmp_path, ext):
    spec = json.loads(DOORS.read_text())
    spec.pop("operations")
    door = spec["entities"].pop()
    door.pop("id")
    door.update(at=[10, 30], rotation_deg=90, scale=2)
    spec["blocks"].append(
        {
            "name": "Bay",
            "entities": [
                door,
                {
                    "type": "dimension",
                    "axis": "x",
                    "from": [0, 0],
                    "to": [900, 0],
                    "offset": -150,
                },
            ],
        }
    )
    spec["entities"] = [
        {"type": "insert", "block": "Bay", "at": [x, 0]} for x in [0, 3000]
    ]
    src = tmp_path / f"bay.{ext}"
    r = cadpeek.create_drawing(spec, src)
    assert (
        cadpeek.query_entities(src, types=["DIMENSION"], count_only=True)["total"] == 2
    )
    rows = cadpeek.query_entities(src, types=["INSERT"], auto_rotate=False)["instances"]
    children = [e for e in rows if e["block_name"] == "DOOR_900"]
    assert sorted(e["x"] for e in children) == [10, 3010]
    assert len({e["handle_hex"] for e in children}) == 1
    out = tmp_path / f"bad.{ext}"
    with pytest.raises(ValueError, match="top-level"):
        cadpeek.edit_drawing(
            src,
            {
                "snapshot_version": r["snapshot_version"],
                "operations": [
                    {
                        "op": "set",
                        "handle_hex": children[0]["handle_hex"],
                        "attributes": {"NUMBER": "wrong"},
                    }
                ],
            },
            out,
        )
    assert not out.exists()
    if ext == "dxf":
        bay = ezdxf.readfile(src).blocks["Bay"]
        attr = bay.query("INSERT")[0].get_attrib("NUMBER")
        assert tuple(attr.dxf.insert) == pytest.approx((-430, 390, 0))
        assert attr.dxf.height == 230 and attr.dxf.rotation == pytest.approx(90)
        assert bay.query("DIMENSION")[0].get_measurement() == 900


@pytest.mark.parametrize("ext", ["dwg", "dxf"])
def test_corner_break_mirror_chain(tmp_path, ext):
    src, out = tmp_path / f"corner.{ext}", tmp_path / f"parts.{ext}"
    r = cadpeek.create_drawing(
        {
            "units": "mm",
            "entities": [line("x", [0, 0], [10, 0]), line("y", [10, 0], [10, 8])],
        },
        src,
    )
    ids = [e["handle_hex"] for e in r["entities"]]
    ops = [
        {"op": "fillet", "handles": ids, "radius": 2, "id": "round"},
        {
            "op": "break",
            "handle_hex": ids[0],
            "at": [3, 1],
            "to": [5, 1],
            "id": "split",
        },
        {
            "op": "mirror",
            "refs": ["round", "split.1"],
            "axis": [[0, 0], [0, 1]],
            "id": "image",
        },
        {
            "op": "array",
            "ref": "image.1",
            "cols": 1,
            "rows": 2,
            "spacing": [0, -6],
            "id": "grid",
        },
        {"op": "set", "ref": "grid.1", "color": 5},
    ]
    result = run(
        "annotate",
        src,
        "--edit",
        "-",
        "-o",
        out,
        "--json",
        stdin=json.dumps({"snapshot_version": r["snapshot_version"], "operations": ops}),
    )
    assert len(result["entities"]) == 5
    assert result["changes"][1]["removed_length"] == pytest.approx(2)
    assert cadpeek.query_entities(out, group_by="type")["groups"] == [
        {"type": "ARC", "count": 2},
        {"type": "LINE", "count": 5},
    ]
    if ext == "dxf":
        doc = ezdxf.readfile(out)
        by_id = {e["id"]: doc.entitydb[e["handle_hex"]] for e in result["entities"]}
        arc = by_id["round"]
        assert tuple(arc.start_point) == pytest.approx((8, 0, 0))
        assert tuple(arc.end_point) == pytest.approx((10, 2, 0))
        assert tuple(by_id["image.0"].dxf.center) == pytest.approx((-8, 2, 0))
        assert tuple(doc.entitydb[ids[0]].dxf.end) == (3, 0, 0)
        assert tuple(doc.entitydb[ids[1]].dxf.start) == (10, 2, 0)
        assert tuple(by_id["grid.1"].dxf.start) == pytest.approx((-5, -6, 0))
        assert tuple(by_id["grid.1"].dxf.end) == pytest.approx((-8, -6, 0))
        assert by_id["grid.1"].dxf.color == 5


def test_chamfer_and_zero_radius_preserve_source_direction(tmp_path):
    p = tmp_path / "corners.dxf"
    spec = {
        "units": "mm",
        "entities": [
            line("a", [10, 0], [-10, 0]),
            line("b", [0, -10], [0, 10]),
            line("c", [20, 0], [24, 0]),
            line("d", [25, 1], [25, 6]),
        ],
        "operations": [
            {
                "op": "chamfer",
                "refs": ["a", "b"],
                "picks": [[-5, 0], [0, 5]],
                "distance": 2,
                "distance2": 3,
            },
            {"op": "fillet", "refs": ["c", "d"], "radius": 0},
            {
                "op": "mirror",
                "refs": ["c", "d"],
                "axis": [[0, 0], [0, 1]],
                "keep_source": False,
            },
        ],
    }
    r = cadpeek.create_drawing(spec, p)
    assert r["entities_created"] == 5
    a, b, c, d, edge = ezdxf.readfile(p).modelspace()
    assert a.dxf.start == edge.dxf.start == (-2, 0, 0)
    assert b.dxf.start == edge.dxf.end == (0, 3, 0)
    assert c.dxf.end == d.dxf.start == (-25, 0, 0)


@pytest.mark.parametrize(
    "operation",
    [
        {"op": "fillet", "refs": ["a", "b"], "radius": 2},
        {"op": "fillet", "refs": ["a", "b"], "radius": 20, "picks": [[3, 0], [0, 3]]},
        {"op": "mirror", "refs": ["a", "a"], "axis": [[0, 1], [1, 0]]},
        {"op": "mirror", "refs": ["a"], "axis": [[1, 0], [1, 0]]},
        {"op": "break", "ref": "a", "at": [0, 0], "to": [0, 1]},
        {"op": "array", "ref": "a", "cols": 50000, "rows": 50000, "spacing": [2, 3]},
        {"op": "set", "ref": "doors.1", "attributes": {"NUMBER": "new", "TYPO": "bad"}},
    ],
)
def test_ambiguous_or_invalid_batch_is_not_published(tmp_path, operation):
    spec = json.loads(DOORS.read_text())
    spec["entities"].extend([line("a", [-5, 0], [5, 0]), line("b", [0, -5], [0, 5])])
    spec["operations"].append(operation)
    with pytest.raises(ValueError, match="operations"):
        cadpeek.create_drawing(spec, tmp_path / "bad.dxf")
    assert not list(tmp_path.iterdir())
