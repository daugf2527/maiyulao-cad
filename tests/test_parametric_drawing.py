"""Read native edits in a new process and independently check DXF geometry."""

import json
import math
from copy import deepcopy

import ezdxf
import pytest
from test_edit_drawing import ROOT, mcp, run

import cadpeek

OPENING = ROOT / "examples/parametric-opening.json"
CLI_CREATE = ("annotate", "--create")


def test_exact_curve_snaps(tmp_path):
    p = tmp_path / "snaps.dxf"
    entities = [
        {"type": "circle", "id": "rim", "center": [0, 0], "radius": 5},
        {
            "type": "arc",
            "id": "upper",
            "center": [6, 0],
            "radius": 5,
            "start_deg": 0,
            "end_deg": 180,
        },
        {
            "type": "polyline",
            "id": "lower",
            "points": [[-5, 0], [5, 0], [8, 0]],
            "bulges": [1, 0, 0],
        },
        {"type": "line", "id": "axis", "from": [0, -10], "to": [0, 10]},
    ]
    for snap in [
        {"snap": "intersection", "of": ["upper", "rim"]},
        {"snap": "intersection", "of": ["axis", "rim"], "near": [0, 8]},
        {"snap": "intersection", "of": ["lower", "axis"]},
        {"snap": "tangent", "of": "rim", "near": [0, 5]},
        {"snap": "perpendicular", "of": "upper", "base": [6, 9]},
        {"snap": "nearest", "of": "lower", "near": [0, -7]},
        {"snap": "parameter", "of": "lower", "index": 0, "parameter": 0.25},
    ]:
        entities.append({"type": "line", "from": [10, 0], "to": snap})
    rows = cadpeek.create_drawing({"units": "mm", "entities": entities}, p)["entities"]
    intersection = rows[4]["snaps"][0]
    assert intersection["point"] == pytest.approx([3, 4])
    assert [v["handle_hex"] for v in intersection["sources"]] == [
        rows[1]["handle_hex"],
        rows[0]["handle_hex"],
    ]
    assert rows[-1]["snaps"][0]["sources"] == [
        {"handle_hex": rows[2]["handle_hex"], "parameter": 0.25, "segment_index": 0}
    ]
    lines = list(ezdxf.readfile(p).modelspace().query("LINE"))[1:]
    q = 5 / math.sqrt(2)
    for line, pt in zip(
        lines,
        [(3, 4), (0, 5), (0, -5), (2.5, math.sqrt(18.75)), (6, 5), (0, -5), (-q, -q)],
        strict=True,
    ):
        assert tuple(line.dxf.end) == pytest.approx((*pt, 0))


@pytest.mark.parametrize("ext", ["dwg", "dxf"])
def test_native_closed_cut_and_bulge_chain(tmp_path, ext):
    p = tmp_path / f"cut.{ext}"
    spec = {
        "units": "mm",
        "entities": [
            {"type": "circle", "center": [0, 0], "radius": 5, "id": "rim"},
            {"type": "line", "from": [0, -7], "to": [0, 7], "id": "knife"},
            {
                "type": "polyline",
                "id": "path",
                "points": [[-5, 0], [5, 0], [10, 0]],
                "bulges": [1, 0, 0],
            },
        ],
        "operations": [
            {
                "op": "offset",
                "ref": "rim",
                "id": "outer",
                "distance": 3,
                "side": "outside",
            },
            {
                "op": "trim",
                "ref": "rim",
                "against": ["knife"],
                "pick": [5, 0],
                "id": "half",
            },
            {"op": "break", "ref": "outer", "at": [0, -8], "to": [8, 0]},
            {"op": "offset", "ref": "half", "distance": 1, "side": "inside"},
            {"op": "break", "ref": "path", "at": [0, -5], "id": "parts"},
            {"op": "join", "refs": ["parts.1", "parts.0"], "id": "reverse"},
            {"op": "offset", "ref": "reverse", "distance": 1, "side": "left"},
        ],
    }
    r = cadpeek.create_drawing(spec, p)
    assert r["changes"][1]["removed_length"] == pytest.approx(math.pi * 5)
    assert r["changes"][2]["removed_length"] == pytest.approx(math.pi * 4)
    assert r["changes"][4]["source_intervals"] == [[0, 0.5], [0.5, 2]]
    assert run("query", p, "--type", "ARC", "--json")["total"] == 3
    if ext == "dxf":
        m = ezdxf.readfile(p).modelspace()
        arcs = sorted(m.query("ARC"), key=lambda a: a.dxf.radius)
        for a, expected in zip(
            arcs, [(4, 90, 270), (5, 90, 270), (8, 0, 270)], strict=True
        ):
            assert (a.dxf.radius, a.dxf.start_angle, a.dxf.end_angle) == pytest.approx(
                expected
            )
        reverse, shifted = m.query("LWPOLYLINE")
        b = -math.tan(math.pi / 8)
        assert [v[0] for v in reverse.get_points("b")] == pytest.approx([0, b, b, 0])
        assert any(abs(v[0]) > 0 for v in shifted.get_points("b"))


@pytest.mark.parametrize("ext", ["dxf", "dwg"])
def test_angular_seam_and_engineering_dimensions(tmp_path, ext):
    p = tmp_path / f"detail.{ext}"
    spec = {
        "units": "mm",
        "dimension_styles": [
            {
                "name": "Arch",
                "arrow_type": "architectural_tick",
                "arrow_size": 4,
                "text_height": 8,
                "extension_offset": 2,
                "extension_length": 3,
                "text_gap": 1,
                "decimals": 0,
            }
        ],
        "entities": [
            {"type": "line", "id": "axis", "from": [0, -120], "to": [0, 120]},
            {
                "type": "arc",
                "center": [0, 0],
                "radius": 100,
                "start_deg": 300,
                "end_deg": 30,
                "id": "rim",
            },
        ],
        "operations": [
            {"op": "extend", "ref": "rim", "end": "end", "to": "axis"},
            {
                "op": "add",
                "type": "dimension",
                "mode": "radius",
                "of": "rim",
                "offset": 45,
                "style": "Arch",
            },
            {
                "op": "add",
                "type": "dimension",
                "mode": "diameter",
                "of": "rim",
                "offset": 45,
                "parameter": 1,
                "style": "Arch",
            },
            {
                "op": "add",
                "type": "dimension",
                "mode": "aligned",
                "from": [0, 0],
                "to": [300, 400],
                "offset": 50,
                "style": "Arch",
            },
        ],
    }
    r = run("annotate", "--create", "-", "-o", p, "--json", stdin=json.dumps(spec))
    assert r["readback_verified"]
    info = run("inspect", p, "--json")["inspect"]
    assert sorted(d["measured_cad"] for d in info["dims"]) == pytest.approx(
        [100, 200, 500]
    )
    if ext == "dxf":
        doc = ezdxf.readfile(p)
        style = doc.dimstyles.get("Arch").dxf
        assert (style.dimtsz, style.dimexo, style.dimexe, style.dimgap) == (4, 2, 3, 1)
        m = doc.modelspace()
        assert m.query("ARC")[0].dxf.end_angle == pytest.approx(90)
        for d, typ, measure, text in zip(
            m.query("DIMENSION"),
            [4, 3, 1],
            [100, 200, 500],
            ["R100", "\u00d8200", "500"],
            strict=True,
        ):
            assert d.dimtype == typ and d.get_measurement() == pytest.approx(measure)
            block = d.get_geometry_block()
            assert not block.query("SOLID")
            # ezdxf preserves DXF Unicode escapes in raw MTEXT.
            assert ezdxf.decode_dxf_unicode(block.query("MTEXT")[0].text).endswith(text)
            assert any(
                math.isclose((l.dxf.end - l.dxf.start).magnitude, 8)
                for l in block.query("LINE")
            )


def opening_grid():
    template = json.loads(OPENING.read_text())
    spec = {**template, "entities": [], "operations": []}
    for i in range(100):
        prefix = f"unit_{i + 1}_"
        x, y = (i % 10) * 7000, (i // 10) * 2400
        for key in ("entities", "operations"):
            for item in deepcopy(template[key]):
                for field in ("from", "to", "center", "at", "pick"):
                    p = item.get(field)
                    if isinstance(p, list):
                        p[0] += x
                        p[1] += y
                    elif isinstance(p, dict):
                        p["of"] = prefix + p["of"]
                for field in ("id", "ref"):
                    if field in item:
                        item[field] = prefix + item[field]
                if "against" in item:
                    item["against"] = [prefix + ref for ref in item["against"]]
                for t in item.get("targets", []):
                    t["of"] = prefix + t["of"]
                spec[key].append(item)
    return spec


@pytest.mark.parametrize("ext", ["dxf", "dwg"])
def test_reopen_and_change_only_37_of_100(tmp_path, ext):
    src, out = tmp_path / f"grid.{ext}", tmp_path / f"edit.{ext}"
    r = run(*CLI_CREATE, "-", "-o", src, "--json", stdin=json.dumps(opening_grid()))
    ids = {e["id"]: e["handle_hex"] for e in r["entities"]}
    driver = ids["unit_37_width"]
    edit = {
        "snapshot_version": r["snapshot_version"],
        "operations": [
            {
                "op": "set_parameter",
                "handle_hex": driver,
                "parameter": "width",
                "value": 1000,
            }
        ],
    }
    result = run("annotate", src, "--edit", "-", "-o", out, "--json", stdin=json.dumps(edit))
    assert result["associations_updated"] and not result["entities"]
    assert len(result["changes"][0]["target_handles"]) == 6
    instances = run("query", out, "--type", "INSERT", "--json")["instances"]
    widths = {e["handle_hex"]: e["attribs"]["WIDTH"] for e in instances}
    assert widths == {
        ids[f"unit_{i}_label"]: ("1000" if i == 37 else "900") for i in range(1, 101)
    }
    dims = run("inspect", out, "--max-texts", "100", "--json")["inspect"]["dims"]
    assert sorted(d["measured_cad"] for d in dims) == [900] * 99 + [1000]
    if ext == "dxf":
        new, old = ezdxf.readfile(out), ezdxf.readfile(src)
        assert not new.audit().errors
        affected = {driver, *result["changes"][0]["target_handles"]}
        for e in old.modelspace():
            if e.dxf.handle not in affected:
                assert new.entitydb[e.dxf.handle].dxfattribs() == e.dxfattribs()
        for i in range(1, 101):
            w = 1000 if i == 37 else 900

            def entity(name, i=i):
                return new.entitydb[ids[f"unit_{i}_{name}"]]

            assert entity("swing").dxf.radius == w
            assert entity("leaf").dxf.end == entity("swing").end_point
            assert entity("upper.1").dxf.start == entity("swing").start_point
            assert entity("lower.1").dxf.start == entity("right").dxf.start
            d = entity("width")
            assert d.get_measurement() == w
            assert d.get_geometry_block().query("MTEXT")[0].text.endswith(str(w))
            assert (
                len([v for v in d.get_xdata("CADPEEK_PARAM_V1") if v.code == 1005]) == 6
            )
        assert new.blocks["Label"].query("ATTDEF")[0].dxf.text == "900"
    edit["snapshot_version"] = result["snapshot_version"]
    edit["operations"][0]["value"] = 800
    second = tmp_path / f"second.{ext}"
    cadpeek.edit_drawing(out, edit, second)
    assert (
        sorted(
            d["measured_cad"]
            for d in run("inspect", second, "--max-texts", "100", "--json")["inspect"][
                "dims"
            ]
        )
        == [800] + [900] * 99
    )


def test_reject_invalid_or_stale_links(tmp_path):
    src = tmp_path / "base.dxf"
    r = run(*CLI_CREATE, OPENING, "-o", src, "--json")
    ids = {e["id"]: e["handle_hex"] for e in r["entities"]}
    op = {
        "op": "set_parameter",
        "handle_hex": ids["width"],
        "parameter": "width",
        "value": 1000,
    }
    out = tmp_path / "bad.dxf"
    for ops in [
        [{**op, "value": 4200}],
        [op, {"op": "set", "handle_hex": ids["leaf"], "to": [2000, 1500]}],
        [{**op, "parameter": "missing"}],
    ]:
        with pytest.raises(ValueError):
            cadpeek.edit_drawing(
                src, {"snapshot_version": r["snapshot_version"], "operations": ops}, out
            )
        assert not out.exists()
    doc = ezdxf.readfile(src)
    doc.entitydb[ids["leaf"]].dxf.end = (2000, 1234)
    doc.saveas(src)
    version = cadpeek.query_entities(src, count_only=True)["snapshot_version"]
    with pytest.raises(ValueError, match="stale parameter"):
        cadpeek.edit_drawing(
            src, {"snapshot_version": version, "operations": [op]}, out
        )
    assert not out.exists()


@pytest.mark.parametrize(
    "op",
    [
        {"op": "offset", "ref": "rim", "distance": 5, "side": "inside"},
        {"op": "extend", "ref": "rim", "to": "axis"},
        {"op": "break", "ref": "rim", "at": [5, 0]},
        {"op": "trim", "ref": "rim", "against": ["axis"], "pick": [0, 5]},
        {
            "op": "add",
            "type": "line",
            "from": [10, 0],
            "to": {"snap": "intersection", "of": ["axis", "rim"]},
        },
        {
            "op": "add",
            "type": "line",
            "from": [10, 0],
            "to": {"snap": "tangent", "of": "rim", "near": [10, 0]},
        },
        {
            "op": "add",
            "type": "line",
            "from": [1, 1],
            "to": {"snap": "tangent", "of": "rim"},
        },
    ],
)
def test_no_guessing_or_partial_publication(tmp_path, op):
    spec = {
        "units": "mm",
        "entities": [
            {"type": "circle", "id": "rim", "center": [0, 0], "radius": 5},
            {"type": "line", "id": "axis", "from": [0, -10], "to": [0, 10]},
        ],
        "operations": [op],
    }
    with pytest.raises(ValueError, match="operations"):
        cadpeek.create_drawing(spec, tmp_path / "bad.dwg")
    assert not list(tmp_path.iterdir())
