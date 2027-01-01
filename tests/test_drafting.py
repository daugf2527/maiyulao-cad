"""Native drawing transactions: independent geometry, receipts and public contracts."""

import json
import subprocess
from pathlib import Path

import ezdxf
import pytest
from test_edit_drawing import CLI, run

import cadpeek

OPENING = Path(__file__).resolve().parents[1] / "examples/opening.json"


def edit(path, receipt, out, *operations):
    return cadpeek.edit(
        path,
        {
            "snapshot_version": receipt["snapshot_version"],
            "operations": list(operations),
        },
        out,
    )


@pytest.mark.parametrize("ext", ["dwg", "dxf"])
def test_opening_without_requery(tmp_path, ext):
    src, dest, final = (tmp_path / f"{name}.{ext}" for name in ("src", "dest", "final"))
    r = run("annotate", "--create", "-", "-o", src, "--json", stdin=OPENING.read_text())
    rows = r["entities"]
    assert (
        r["entities_created"] == len(rows) == len({x["handle_hex"] for x in rows}) == 7
    )
    handles = {x["id"]: x["handle_hex"] for x in rows}
    changes = r["changes"]
    assert [c["removed_length"] for c in changes if c["op"] == "trim"] == pytest.approx(
        [900, 900]
    )
    before = src.read_bytes()
    # Shift the jamb and reuse its *new* endpoints, not a cached scene.
    jamb = handles["door_right"]
    start = {"snap": "endpoint", "of": jamb, "end": "start"}
    end = {"snap": "endpoint", "of": jamb, "end": "end"}
    r2 = edit(
        src,
        r,
        dest,
        {"op": "move", "handle_hex": jamb, "etype": "LINE", "delta": [100, 0]},
        {"op": "set", "handle_hex": handles["lower.1"], "from": start},
        {"op": "set", "handle_hex": handles["upper.1"], "from": end},
        {
            "op": "set",
            "handle_hex": handles["width"],
            "to": start,
            "offset": -600,
            "text_override": "1000 (clear)",
        },
    )
    assert before == src.read_bytes()
    assert r2["snapshot_version"] != r["snapshot_version"]
    line = {
        "op": "set",
        "handle_hex": jamb,
        "layer": "A-DIM",
        "color": 5,
        "lineweight": 35,
    }
    with pytest.raises(Exception, match="InputChanged"):
        edit(dest, r, final, line)
    assert not final.exists()
    r3 = edit(dest, r2, final, line)
    assert (
        r3["snapshot_version"]
        == run("query", final, "--layout", "Model", "--json")["snapshot_version"]
    )
    if ext == "dxf":
        for path, width in ((src, 900), (final, 1000)):
            doc = ezdxf.readfile(path)
            m = doc.modelspace()
            assert set(handles.values()) == {e.dxf.handle for e in m}
            (dim,) = m.query("DIMENSION")
            assert dim.get_measurement() == pytest.approx(width)
            for y in (0, 240):
                spans = sorted(
                    (e.dxf.start.x, e.dxf.end.x)
                    for e in m.query("LINE")
                    if e.dxf.start.y == e.dxf.end.y == y
                )
                assert spans == [(0, 2000), (2000 + width, 6000)]
        assert dim.dxf.text == "1000 (clear)" and dim.dxf.defpoint.y == -600
        assert any(
            "1000 (clear)" in t.text for t in dim.get_geometry_block().query("MTEXT")
        )
        d = doc.entitydb[jamb].dxf
        assert (d.layer, d.color, d.lineweight) == ("A-DIM", 5, 35)
    else:
        info = run("inspect", final, "--json")["inspect"]
        assert info["dims"][0]["measured_cad"] == pytest.approx(1000)


def test_snap_join_and_rollback(tmp_path):
    p, out = tmp_path / "src.dxf", tmp_path / "next.dxf"
    r = cadpeek.create(
        {
            "units": "mm",
            "entities": [
                {"type": "line", "from": [0, 0], "to": [4, 0], "id": "a"},
                {"type": "line", "from": [6, -4], "to": [6, 4], "id": "b"},
                {
                    "type": "circle",
                    "center": {"snap": "midpoint", "of": "a"},
                    "radius": 2,
                    "id": "c",
                },
            ],
        },
        p,
    )
    a, b, c = [e["handle_hex"] for e in r["entities"]]
    extend = {"op": "extend", "handle_hex": a, "to": b}
    cross = {"snap": "intersection", "of": [a, b]}
    add = {"op": "add", "type": "line", "id": "return", "from": cross, "to": [6, 5]}
    ambiguous = {
        "op": "add",
        "type": "circle",
        "center": {"snap": "endpoint", "of": a},
        "radius": 1,
    }
    original = p.read_bytes()
    with pytest.raises(ValueError, match="AMBIGUOUS_SNAP"):
        edit(p, r, out, extend, add, ambiguous)
    assert not out.exists() and original == p.read_bytes()
    r2 = edit(
        p,
        r,
        out,
        extend,
        add,
        {"op": "join", "refs": [a, "return"], "id": "path"},
        {
            "op": "add",
            "type": "line",
            "from": {"snap": "center", "of": c},
            "to": {"snap": "vertex", "of": "path", "index": 2},
        },
    )
    doc = ezdxf.readfile(out)
    (poly,) = doc.modelspace().query("LWPOLYLINE")
    assert list(poly.get_points("xy")) == [(0, 0), (6, 0), (6, 5)]
    assert (
        doc.entitydb.get(a) is None
        and poly.dxf.handle == r2["changes"][2]["new_handle_hex"]
    )
    assert tuple(doc.modelspace()[-1].dxf.start) == (2, 0, 0)
    assert tuple(doc.modelspace()[-1].dxf.end) == (6, 5, 0)


@pytest.mark.parametrize("ext", ["dwg", "dxf"])
def test_native_fields(tmp_path, ext):
    p = tmp_path / f"sheet.{ext}"
    spec = {
        "units": "mm",
        "linetypes": [{"name": "DASHED", "pattern": [12.7, -6.35]}],
        "layers": [
            {
                "name": "A",
                "color": 7,
                "lineweight": "0.50mm",
                "linetype": "DASHED",
                "plot": False,
            }
        ],
        "layouts": [
            {
                "name": "A3",
                "paper_mm": [420, 297],
                "viewports": [
                    {
                        "center": [210, 150],
                        "size": [390, 268],
                        "scale": 50,
                        "view_center": [1000, 200],
                    }
                ],
            }
        ],
        "entities": [
            {
                "type": "text",
                "at": [296, 46],
                "value": "PLAN",
                "height": 5,
                "justify": "MC",
            },
            {
                "type": "hatch",
                "points": [[0, 0], [300, 0], [300, 400]],
                "pattern": "ANSI31",
                "pattern_scale": 47,
                "pattern_angle": 15,
                "origin": [3, 5],
            },
            {
                "type": "polyline",
                "layer": "A",
                "points": [[0, 0], [100, 0], [100, 100]],
                "bulges": [0, 0.414, 0],
            },
            {
                "type": "dimension",
                "axis": "x",
                "from": [0, 0],
                "to": [240, 0],
                "offset": 200,
                "text_override": "240 (clear)",
            },
            {"type": "dimension", "axis": "x", "chain": True, "to": [510, 0]},
            {"type": "dimension", "continue_from": 4, "to": [620, 0]},
        ],
    }
    assert cadpeek.create(spec, p)["readback_verified"]
    if ext == "dxf":
        doc = ezdxf.readfile(p)
        layer = doc.layers.get("A").dxf
        assert (layer.lineweight, layer.linetype, layer.plot) == (50, "DASHED", 0)
        text, hatch, poly, *dims = doc.modelspace()
        assert (text.dxf.halign, text.dxf.valign) == (1, 2)
        assert tuple(text.dxf.align_point) == (296, 46, 0)
        assert hatch.dxf.pattern_name == "ANSI31" and hatch.dxf.pattern_scale == 47
        assert hatch.pattern.lines[0].angle == pytest.approx(60)
        assert tuple(hatch.pattern.lines[0].base_point) == (3, 5)
        assert poly[1][-1] == pytest.approx(0.414)
        assert [d.get_measurement() for d in dims] == pytest.approx([240, 270, 110])
        assert dims[0].dxf.text == "240 (clear)"
        assert (
            doc.layouts.get("A3").query("VIEWPORT[id==2]")[0].dxf.view_height == 13400
        )


@pytest.mark.parametrize("ext", ["dwg", "dxf"])
def test_first_dimensions_on_existing_blocks(tmp_path, ext):
    p, q = tmp_path / f"before.{ext}", tmp_path / f"after.{ext}"
    spec = {
        "units": "mm",
        "blocks": [
            {
                "name": f"B{i}",
                "entities": [{"type": "circle", "center": [0, 0], "radius": 2}],
            }
            for i in range(205)
        ],
        "entities": [
            {"type": "insert", "block": f"B{i}", "at": [i * 10, 0]} for i in range(205)
        ],
    }
    r = cadpeek.create(spec, p)
    ops = [
        {
            "op": "add",
            "type": "dimension",
            "axis": "x",
            "from": [0, 0],
            "to": [50, 0],
            "offset": 60,
            "id": "first",
        },
        {"op": "set", "ref": "first", "to": [60, 0]},
        *[
            {
                "op": "add",
                "type": "dimension",
                "axis": "x",
                "chain": True,
                "to": [i * 50, 0],
            }
            for i in range(2, 42)
        ],
        {"op": "add", "type": "line", "id": "edge", "from": [0, 0], "to": [10, 0]},
        {"op": "scale", "ref": "edge", "etype": "LINE", "center": [0, 0], "factor": 2},
    ]
    out = edit(p, r, q, *ops)
    assert out["readback_verified"] and len(out["entities"]) == 42
    assert cadpeek.query(q, group_by="block_name")["groups"] == [
        {"block_name": name, "count": 1} for name in sorted(f"B{i}" for i in range(205))
    ]
    assert (
        cadpeek.query(q, types=["DIMENSION"], count_only=True)["total"] == 41
    )
    if ext == "dxf":
        doc = ezdxf.readfile(q)
        assert [d.get_measurement() for d in doc.modelspace().query("DIMENSION")] == [
            60,
            40,
        ] + [50] * 39
        assert doc.modelspace().query("LINE")[0].dxf.end.x == 20


def test_instance_query_and_mcp_error(tmp_path):
    p = tmp_path / "blocks.dxf"
    spec = {
        "units": "mm",
        "blocks": [
            {
                "name": "PAIR",
                "entities": [
                    {"type": "line", "from": [0, 0], "to": [1, 0]},
                    {"type": "circle", "center": [0, 0], "radius": 1},
                ],
            }
        ],
        "entities": [
            {"type": "insert", "block": "PAIR", "at": [i * 3, 0]} for i in range(205)
        ],
    }
    cadpeek.create(spec, p)
    q = cadpeek.query(p, types=["INSERT"], limit=0)
    assert q["total"] == len(q["instances"]) == 205
    assert cadpeek.query(p, count_only=True)["total"] == 410
    assert run("query", p, "--type", "INSERT", "--count-only", "--json")["total"] == 205
    for key in ("block_name", "layer"):
        counts = run("query", p, "--type", "INSERT", "--group-by", key, "--limit", "1", "--json")
        assert counts["total"] == 205 and "instances" not in counts
        assert counts["groups"] == [
            {key: "PAIR" if key == "block_name" else "0", "count": 205}
        ]
    bad_spec = {
        "units": "mm",
        "entities": [
            {"type": "circle", "center": [0, 0], "radius": 1, "bogus": True}
        ],
    }
    bad_out = tmp_path / "bad.dxf"
    proc = subprocess.run(
        [CLI, "annotate", "--create", "-", "-o", str(bad_out), "--json"],
        input=json.dumps(bad_spec),
        capture_output=True,
        text=True,
        timeout=30,
    )
    assert proc.returncode != 0
    assert json.loads(proc.stdout)["error_code"] == "INVALID_ARGS"
    assert not bad_out.exists()


DIM_ROWS = (
    'd.raw({type: "dimension", axis: "x", from: [0, 0], to: [100, 0], offset: 20});',
    'd.raw({type: "dimension", axis: "x", from: [200, 0], to: [300, 0], offset: 30});',
)
LINE_ROW = 'd.raw({type: "line", from: [0, 0], to: [400, 0]});'


def dims_and_line(last, line_after):
    """Two dimensions, then the immediate LINE and `last` in either order."""
    tail = [f"d.raw({last});", LINE_ROW] if line_after else [LINE_ROW, f"d.raw({last});"]
    return "\n".join(["const d = new cad.Drawing();", *DIM_ROWS, *tail]) + "\n"


def eval_script(ws, code):
    return subprocess.run(
        [CLI, "eval", "--workspace", str(ws), "--code", code, "--json"],
        capture_output=True,
        text=True,
        timeout=30,
    )


# A trailing LINE separates the input index (deferred_after[i] + i) from the
# old "immediate count + deferred position" numbering, which is one higher.
LINE_PLACES = pytest.mark.parametrize(
    "line_after", [False, True], ids=["line_before", "line_after"]
)


@LINE_PLACES
@pytest.mark.parametrize(
    ("last", "expected"),
    [
        ('{type: "dimension", continue_from: 1, to: [500, 0]}', (300, 500, 30)),
        ('{type: "dimension", continue_from: 0, to: [500, 0]}', (100, 500, 20)),
        ('{type: "dimension", baseline_from: 1, to: [500, 0], offset: 60}', (200, 500, 60)),
        ('{type: "dimension", baseline_from: 0, to: [500, 0], offset: 60}', (0, 500, 60)),
    ],
)
def test_dimension_refs_around_an_immediate_line_follow_input_index(
    tmp_path, last, expected, line_after
):
    """A LINE before or after the referencing dimension never shifts what it refers to (#1227)."""
    saves = 'cad.create(d.toSpec(), "spec.dxf");\nd.save("session.dxf");\n'
    code = dims_and_line(last, line_after) + saves
    proc = eval_script(tmp_path, code)
    assert proc.returncode == 0, (proc.stdout, proc.stderr)
    types = ["DIMENSION", "DIMENSION", "LINE", "DIMENSION"]
    if line_after:
        types[2:] = ["DIMENSION", "LINE"]
    for name in ("spec.dxf", "session.dxf"):
        doc = ezdxf.readfile(tmp_path / name)
        entities = list(doc.modelspace())
        assert [e.dxftype() for e in entities] == types, name
        dim = [e for e in entities if e.dxftype() == "DIMENSION"][-1].dxf
        got = (dim.defpoint2.x, dim.defpoint3.x, dim.defpoint.y)
        assert got == pytest.approx(expected), name


@LINE_PLACES
@pytest.mark.parametrize(
    ("ref", "message"),
    [
        ("continue_from: 2", "no preceding dimension to continue"),
        ("continue_from: 3", "no preceding dimension to continue"),
        ("baseline_from: 2", "baseline_from needs its own offset"),
        ("continue_from: -1", "continue_from must be an earlier index"),
    ],
)
@pytest.mark.parametrize("save", ['cad.create(d.toSpec(), "out.dxf");', 'd.save("out.dxf");'])
def test_dimension_ref_errors_name_the_input_index_on_both_paths(
    tmp_path, ref, message, save, line_after
):
    """Both save paths reject a reference to the LINE, to itself, to a later entity or before 0,
    and prefix the error with the referencing entity's input index (#1227, #1237)."""
    if line_after and ref == "baseline_from: 2":
        # Index 2 is the entity itself; refer to the dimension chain instead.
        ref = "baseline_from: 1"
    code = dims_and_line(f'{{type: "dimension", {ref}, to: [500, 0]}}', line_after) + save + "\n"
    proc = eval_script(tmp_path, code)
    assert proc.returncode != 0
    idx = 2 if line_after else 3
    assert f"entities[{idx}]: {message}" in proc.stdout + proc.stderr
    assert f"entities[{idx + 1}]" not in proc.stdout + proc.stderr
    assert not (tmp_path / "out.dxf").exists()
