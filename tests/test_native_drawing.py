"""Check edits against known coordinates and native sheet records."""
import json
from pathlib import Path

import cadpeek
import ezdxf
import pytest

from test_edit_drawing import mcp, run

DETAIL = Path(__file__).resolve().parents[1] / "examples/detail-sheet.json"


def detail():
    return json.loads(DETAIL.read_text(encoding="utf-8"))


@pytest.mark.parametrize("ext", ["dwg", "dxf"])
def test_mixed_edit(tmp_path, ext):
    src = tmp_path / f"source.{ext}"
    out = tmp_path / f"out.{ext}"
    cadpeek.create_drawing({"units": "mm", "entities": [
        {"type": "line", "from": [1, 2], "to": [3, 4]},
        {"type": "circle", "center": [5, 5], "radius": 2},
        {"type": "arc", "center": [3, 0], "radius": 1, "start_deg": 0, "end_deg": 90},
        {"type": "text", "at": [20, 20], "value": "remove", "height": 3},
        {"type": "rect", "from": [0, 0], "to": [5, 6]},
    ]}, src)
    original = src.read_bytes()
    data = cadpeek.query_entities(src, layout="Model", auto_rotate=False)
    handles = {e["etype"]: e["handle_hex"] for e in data["entities"]}
    actions = [
        ("LINE", "rotate", dict(center=[1, 2], angle_deg=90)),
        ("CIRCLE", "scale", dict(center=[0, 0], factor=2)),
        ("ARC", "copy", dict(delta=[10, 0])),
        ("TEXT", "delete", {}),
        ("LWPOLYLINE", "move", dict(delta=[2, 3])),
    ]
    spec = {"snapshot_version": data["snapshot_version"],
            "operations": [dict(op=op, etype=t, handle_hex=handles[t], **args) for t, op, args in actions]}
    result = run("annotate", src, "--edit", "-", "-o", out, "--json", stdin=json.dumps(spec))
    assert result["readback_verified"] and result["scope"] == "model_entities"
    assert src.read_bytes() == original
    copied = result["changes"][2]["new_handle_hex"]
    assert copied not in handles.values()
    rows = {e["handle_hex"]: e for e in cadpeek.query_entities(out)["entities"]}
    assert set(rows) == set(handles.values()) - {handles["TEXT"]} | {copied}
    for t, bbox in {"CIRCLE": [6, 6, 14, 14], "ARC": [3, 0, 4, 1],
                    "LWPOLYLINE": [2, 3, 7, 9], "LINE": [-1, 2, 1, 4]}.items():
        assert rows[handles[t]]["bbox"] == pytest.approx(bbox)
    assert rows[copied]["bbox"] == pytest.approx([13, 0, 14, 1])
    for invalid in (dict(factor=0), dict(factor=-1), dict(etype="LINE"), dict(factor=1)):
        batch = dict(spec, operations=[spec["operations"][0], dict(spec["operations"][1], **invalid)])
        with pytest.raises(ValueError, match="InvalidArgs"):
            cadpeek.edit_drawing(src, batch, tmp_path / f"bad.{ext}")
    assert set(tmp_path.iterdir()) == {src, out}


def test_sheet_native_geometry_and_views(tmp_path):
    previews = {}
    for ext in ["dwg", "dxf"]:
        src = tmp_path / f"detail.{ext}"
        info = run("annotate", "--create", DETAIL, "-o", src, "--json")
        assert info["viewports_created"] == info["layouts_created"] == info["dimension_styles_created"] == 1
        for layout in ["Model", "Detail Sheet"]:
            image = tmp_path / f"{ext}-{layout}.png"
            run("render", src, "--layout", layout, "-o", image, "--max-px", "800", "--json")
            assert previews.setdefault(layout, image.read_bytes()) == image.read_bytes()
        q = cadpeek.query_entities(src, layout="Model", auto_rotate=False)
        items = {e["etype"]: e for e in q["entities"]}
        assert set(items) == {"MTEXT", "HATCH", "ELLIPSE", "SPLINE", "DIMENSION"}
        assert "板件开孔" in items["MTEXT"]["text"].splitlines()[1]
        assert items["ELLIPSE"]["bbox"] == pytest.approx([17, 11.9, 53, 28.1])
        ops = [dict(op="move", etype=t, handle_hex=e["handle_hex"], delta=[2, 1])
               for t, e in items.items() if t != "DIMENSION"]
        out = tmp_path / f"edited.{ext}"
        cadpeek.edit_drawing(src, dict(snapshot_version=q["snapshot_version"], operations=ops), out)
        for row in cadpeek.query_entities(out, layout="Model")["entities"]:
            dx, dy = (0, 0) if row["etype"] == "DIMENSION" else (2, 1)
            x0, y0, x1, y1 = items[row["etype"]]["bbox"]
            assert row["bbox"] == pytest.approx([x0 + dx, y0 + dy, x1 + dx, y1 + dy])
    doc = ezdxf.readfile(tmp_path / "detail.dxf")
    model = doc.modelspace()
    assert len(model.query("HATCH")[0].paths) == 2
    assert model.query("SPLINE")[0].dxf.degree == 3
    assert len(model.query("SPLINE")[0].control_points) == 4
    assert model.query("MTEXT")[0].plain_text().splitlines()[1] == "板件开孔与曲线轮廓"
    assert model.query("DIMENSION")[0].dxf.dimstyle == "Detail"
    style = doc.dimstyles.get("Detail").dxf
    assert (style.dimtxt, style.dimasz, style.dimdec) == (3, 2, 1)
    sheet = doc.layouts.get("Detail Sheet")
    assert (sheet.dxf.paper_width, sheet.dxf.paper_height) == (210, 148)
    view, = [v for v in sheet.query("VIEWPORT") if v.dxf.id > 1]
    assert (view.dxf.width, view.dxf.height, view.dxf.view_height) == (180, 110, 110)
    assert tuple(view.dxf.view_center_point)[:2] == (70, 22)
    audit = doc.audit()
    assert not audit.errors and not audit.fixes


@pytest.mark.parametrize("invalid", [
    {"type": "hatch", "points": [[0, 0], [1, 1], [0, 1], [1, 0]]},
    {"type": "hatch", "points": [[0, 0], [4, 0], [4, 4]], "holes": [[[6, 0], [7, 0], [7, 1]]]},
    {"type": "ellipse", "center": [0, 0], "major_axis": [0, 0], "ratio": 0.6},
    {"type": "ellipse", "center": [0, 0], "major_axis": [3, 0], "ratio": 2},
    {"type": "spline", "degree": 3, "control_points": [[0, 0], [1, 2], [3, 4]]},
    {"type": "mtext", "at": [0, 0], "height": 2, "width": -1, "value": "X"},
    {"type": "dimension", "from": [0, 0], "to": [5, 0], "axis": "x", "offset": 2, "style": "missing"},
])
def test_bad_geometry(tmp_path, invalid):
    with pytest.raises(ValueError, match="InvalidArgs"):
        cadpeek.create_drawing({"units": "mm", "entities": [invalid]}, tmp_path / "bad.dwg")
    assert not list(tmp_path.iterdir())


def test_invalid_sheet_and_style(tmp_path):
    for name in ["viewport", "duplicate", "style"]:
        spec = detail()
        if name == "viewport":
            spec["layouts"][0]["viewports"][0]["center"] = [0, 0]
        elif name == "duplicate":
            spec["layouts"].append(spec["layouts"][0])
        else:
            spec["dimension_styles"][0]["decimals"] = 9
        with pytest.raises(ValueError, match="InvalidArgs"):
            cadpeek.create_drawing(spec, tmp_path / "bad.dxf")
        assert not list(tmp_path.iterdir())


@pytest.mark.parametrize("ext", ["dxf", "dwg"])
def test_requery_copy_in_multiple_views(tmp_path, ext):
    spec = detail()
    spec["layouts"].append({"name": "Layout1", "paper_mm": [210, 148], "viewports": [
        {"center": [50, 70], "size": [80, 100], "view_center": [35, 20], "view_height": 80},
        {"center": [160, 70], "size": [80, 100], "view_center": [100, 20], "view_height": 80},
    ]})
    path = tmp_path / f"original.{ext}"
    result = run("annotate", "--create", "-", "-o", path, "--json", stdin=json.dumps(spec))
    assert result["layouts_created"] == 2 and result["viewports_created"] == 3
    projected = cadpeek.query_entities(path, layout="Layout1")["entities"]
    ellipse, = [i for i in projected if i["etype"] == "ELLIPSE"]
    assert ellipse["bbox"] == pytest.approx([27.5, 59.875, 72.5, 80.125])
    query = cadpeek.query_entities(path, layout="Model")
    original, = [e for e in query["entities"] if e["etype"] == "ELLIPSE"]
    handle = original["handle_hex"]
    for op, arguments, bounds in [
        ("copy", dict(delta=[55, 0]), [72, 11.9, 108, 28.1]),
        ("rotate", dict(center=[90, 20], angle_deg=90), [81.9, 2, 98.1, 38]),
        ("scale", dict(center=[90, 20], factor=0.8), [83.52, 5.6, 96.48, 34.4]),
        ("delete", {}, None),
    ]:
        out = tmp_path / f"{op}.{ext}"
        request = {"snapshot_version": query["snapshot_version"], "operations": [
            dict(op=op, handle_hex=handle, etype="ELLIPSE", **arguments)
        ]}
        edit = run("annotate", path, "--edit", "-", "-o", out, "--json", stdin=json.dumps(request))
        handle = edit["changes"][0].get("new_handle_hex", handle)
        path = out
        query = cadpeek.query_entities(path, layout="Model")
        ellipses = {e["handle_hex"]: e for e in query["entities"] if e["etype"] == "ELLIPSE"}
        assert ellipses[original["handle_hex"]] == original
        if bounds is None:
            assert handle not in ellipses
        else:
            assert ellipses[handle]["bbox"] == pytest.approx(bounds)
    if ext == "dxf":
        doc = ezdxf.readfile(path)
        assert len(doc.layouts.get("Layout1").query("VIEWPORT")) == 3
        assert len(doc.layouts.get("Detail Sheet").query("VIEWPORT")) == 2
        audit = doc.audit()
        assert not audit.errors and not audit.fixes
