"""PaperSpace viewports use their own annotation scale in Scene IR (#1748).

`render` resolved each VIEWPORT's `ASDK_XREC_ANNOTATION_SCALE_INFO` scale, but
`query` / `inspect` expanded every viewport at the drawing's `$CANNOSCALE`: an
MTEXT carrying only the viewport's 1:50 representation vanished, and one
carrying both 1:50 and 1:100 came back at its 1:100 position.
"""

import json
import os
from pathlib import Path
import subprocess

import pytest

ezdxf = pytest.importorskip("ezdxf")


def _binary():
    configured = os.environ.get("MAIYULAO_CAD_BIN")
    if configured:
        return str(Path(configured).resolve())
    target = Path(__file__).resolve().parents[1] / "rust" / "cadpeek_rs" / "target"
    for profile in ("debug", "release"):
        name = "maiyulao-cad.exe" if os.name == "nt" else "maiyulao-cad"
        native = target / profile / name
        if native.is_file():
            return str(native)
    pytest.skip("Build the CLI or set MAIYULAO_CAD_BIN")


def _attach_xdict(txt, ent_handle, xdict_handle):
    marker = f"  5\n{ent_handle}\n"
    idx = txt.index(marker) + len(marker)
    return txt[:idx] + f"102\n{{ACAD_XDICTIONARY\n360\n{xdict_handle}\n102\n}}\n" + txt[idx:]


def _mtext_context(handle, owner, scale_handle, default_flag, x, y):
    return (
        f"  0\nACDB_MTEXTOBJECTCONTEXTDATA_CLASS\n  5\n{handle}\n330\n{owner}\n"
        f"100\nAcDbObjectContextData\n 70\n4\n290\n{default_flag}\n"
        f"100\nAcDbAnnotScaleObjectContextData\n340\n{scale_handle}\n 70\n1\n"
        " 10\n1.0\n 20\n0.0\n 30\n0.0\n"
        f" 11\n{x}\n 21\n{y}\n 31\n0.0\n"
        " 40\n40.0\n 41\n10.0\n 42\n30.0\n 43\n5.0\n 71\n0\n"
    )


def _dictionary(handle, owner, entries):
    body = "".join(f"  3\n{name}\n350\n{target}\n" for name, target in entries)
    return f"  0\nDICTIONARY\n  5\n{handle}\n330\n{owner}\n100\nAcDbDictionary\n281\n1\n{body}"


def _write_drawing(path: Path) -> None:
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_lwpolyline([(0, 0), (100, 0), (100, 100), (0, 100)], close=True)
    mt1 = msp.add_mtext("ONLY_1_50", dxfattribs={"char_height": 5.0, "insert": (20, 70)})
    mt2 = msp.add_mtext("BOTH_SCALES", dxfattribs={"char_height": 5.0, "insert": (20, 30)})
    vp = doc.layout("Layout1").add_viewport(
        center=(50, 50), size=(100, 100), view_center_point=(50, 50), view_height=100, status=2
    )
    doc.saveas(path)

    txt = path.read_text(encoding="utf-8")
    hdr_end = txt.index("  0\nENDSEC\n")
    txt = (
        txt[:hdr_end]
        + "  9\n$CANNOSCALE\n  1\n1:100\n  9\n$CANNOSCALEVALUE\n 40\n0.01\n"
        + txt[hdr_end:]
    )
    root_h = doc.rootdict.dxf.handle
    txt = _attach_xdict(txt, mt1.dxf.handle, "E100")
    txt = _attach_xdict(txt, mt2.dxf.handle, "E200")
    txt = _attach_xdict(txt, vp.dxf.handle, "E300")
    obj_sec = txt.index("OBJECTS\n")
    rd_idx = txt.index(f"  5\n{root_h}\n", obj_sec)
    rd_end = txt.index("  0\n", rd_idx)
    add_root = ""
    if "AcDbVariableDictionary" not in txt[rd_idx:rd_end]:
        add_root += "  3\nAcDbVariableDictionary\n350\nE010\n"
    if "ACAD_SCALELIST" not in txt[rd_idx:rd_end]:
        add_root += "  3\nACAD_SCALELIST\n350\nE020\n"
    txt = txt[:rd_end] + add_root + txt[rd_end:]

    objs = "".join([
        _dictionary("E010", root_h, [("ANNOALLVISIBLE", "E011")]),
        "  0\nDICTIONARYVAR\n  5\nE011\n330\nE010\n100\nDictionaryVariables\n280\n0\n  1\n0\n",
        _dictionary("E020", root_h, [("A0", "E021"), ("A1", "E022")]),
        "  0\nSCALE\n  5\nE021\n330\nE020\n100\nAcDbScale\n300\n1:50\n140\n1.0\n141\n50.0\n290\n0\n",
        "  0\nSCALE\n  5\nE022\n330\nE020\n100\nAcDbScale\n300\n1:100\n140\n1.0\n141\n100.0\n290\n0\n",
        # ONLY_1_50: a single 1:50 representation at (20, 70).
        _dictionary("E100", mt1.dxf.handle, [("AcDbContextDataManager", "E101")]),
        _dictionary("E101", "E100", [("ACDB_ANNOTATIONSCALES", "E102")]),
        _dictionary("E102", "E101", [("*A0", "E103")]),
        _mtext_context("E103", "E102", "E021", 1, "20.0", "70.0"),
        # BOTH_SCALES: 1:50 at (20, 80) and 1:100 at (75, 20).
        _dictionary("E200", mt2.dxf.handle, [("AcDbContextDataManager", "E201")]),
        _dictionary("E201", "E200", [("ACDB_ANNOTATIONSCALES", "E202")]),
        _dictionary("E202", "E201", [("*A0", "E203"), ("*A1", "E204")]),
        _mtext_context("E203", "E202", "E021", 1, "20.0", "80.0"),
        _mtext_context("E204", "E202", "E022", 0, "75.0", "20.0"),
        # The Layout1 viewport is bound to 1:50.
        _dictionary("E300", vp.dxf.handle, [("ASDK_XREC_ANNOTATION_SCALE_INFO", "E301")]),
        "  0\nXRECORD\n  5\nE301\n330\nE300\n100\nAcDbXrecord\n280\n1\n340\nE021\n",
    ])
    end_obj = txt.index("  0\nENDSEC\n", obj_sec)
    path.write_text(txt[:end_obj] + objs + txt[end_obj:], encoding="utf-8")


def _run(binary, cwd, *args):
    out = subprocess.run(
        [binary, *args, "--json"], cwd=cwd, capture_output=True, text=True, timeout=120
    )
    assert out.returncode == 0, out.stderr
    return json.loads(out.stdout)


@pytest.fixture(scope="module")
def drawing(tmp_path_factory):
    root = tmp_path_factory.mktemp("vp_anno_1748")
    _write_drawing(root / "vp_anno.dxf")
    return _binary(), root


def _texts_by_name(rows):
    return {row["text"]: row for row in rows}


def test_query_layout_uses_viewport_annotation_scale(drawing):
    binary, root = drawing
    payload = _run(binary, root, "query", "vp_anno.dxf", "--layout", "Layout1", "--type", "ANY_TEXT")
    rows = _texts_by_name(payload["entities"])
    assert set(rows) == {"ONLY_1_50", "BOTH_SCALES"}, payload["entities"]
    only = rows["ONLY_1_50"]["bbox"]
    both = rows["BOTH_SCALES"]["bbox"]
    assert only[0] == pytest.approx(20.0) and only[3] == pytest.approx(70.0), only
    assert both[0] == pytest.approx(20.0) and both[3] == pytest.approx(80.0), both


def test_inspect_layout_uses_viewport_annotation_scale(drawing):
    binary, root = drawing
    payload = _run(binary, root, "inspect", "vp_anno.dxf", "--layout", "Layout1", "--full")
    rows = _texts_by_name(payload["inspect"]["texts"])
    assert set(rows) == {"ONLY_1_50", "BOTH_SCALES"}, payload["inspect"]["texts"]
    assert (rows["ONLY_1_50"]["x"], rows["ONLY_1_50"]["y"]) == pytest.approx((20.0, 70.0))
    assert (rows["BOTH_SCALES"]["x"], rows["BOTH_SCALES"]["y"]) == pytest.approx((20.0, 80.0))


def test_model_space_keeps_cannoscale(drawing):
    binary, root = drawing
    payload = _run(binary, root, "query", "vp_anno.dxf", "--type", "ANY_TEXT")
    rows = _texts_by_name(payload["entities"])
    assert set(rows) == {"BOTH_SCALES"}, payload["entities"]
    bbox = rows["BOTH_SCALES"]["bbox"]
    assert bbox[0] == pytest.approx(75.0) and bbox[3] == pytest.approx(20.0), bbox


def test_render_labels_match_query(drawing):
    binary, root = drawing
    _run(binary, root, "render", "vp_anno.dxf", "--layout", "Layout1", "-o", "vp.png",
         "--labels-json", "vp_labels.json")
    labels = json.loads((root / "vp_labels.json").read_text())["labels"]
    got = {label["text"]: label["world_xy"] for label in labels}
    assert got["ONLY_1_50"] == pytest.approx([20.0, 65.0])
    assert got["BOTH_SCALES"] == pytest.approx([20.0, 75.0])
