"""Issue #1751: an ACAD_TABLE cell FIELD shows its live value, as `inspect.evaluated_fields` does.

A table cell linked to a DIESEL or AcObjProp FIELD whose cache went stale (`STALE_999`) or was
never evaluated (`####`) must read the live value in `inspect.native_tables`, `query`
(`ACAD_TABLE_CELL`) and `render --labels-json`, following the same rule as TEXT/MTEXT/ATTRIB
fields. A table formula (`AcExpr`) keeps a usable cache (#1324).
"""
import json
import subprocess

import common
import pytest

ezdxf = pytest.importorskip("ezdxf")

STALE_GRID = [["ITEM", "VAL"], ["STALE_999", "####"], ["SUM", "$5.00"]]
LIVE_GRID = [["ITEM", "VAL"], ["30", "10.00"], ["SUM", "$5.00"]]


def run(*args):
    proc = subprocess.run([common.cad_bin(), *args], capture_output=True, text=True, timeout=25, check=False)
    assert proc.returncode == 0, proc.stderr[-2000:]
    return proc.stdout


def _cell(text, field=None):
    link = f"344\n{field}\n" if field else ""
    return f"171\n1\n172\n0\n173\n0\n174\n0\n175\n1\n176\n1\n{link}  1\n{text}\n"


def _field(handle, owner, evaluator, code, cache, *, children=(), refs=(), value_type=9):
    kids = f" 90\n{len(children)}\n" + "".join(f"360\n{c}\n" for c in children)
    objs = f" 97\n{len(refs)}\n" + "".join(f"331\n{r}\n" for r in refs)
    return (
        f"  0\nFIELD\n  5\n{handle}\n330\n{owner}\n100\nAcDbField\n  1\n{evaluator}\n  2\n{code}\n"
        f"{kids}{objs} 91\n63\n 92\n0\n 94\n9\n 95\n2\n 96\n0\n301\n{cache}\n 98\n{value_type}\n"
    )


def build(path):
    doc = ezdxf.new("R2010")
    circle = doc.modelspace().add_circle((0, 0), radius=10.0)
    doc.saveas(path)
    txt = path.read_text(encoding="utf-8")
    ms_h, c_h = doc.modelspace().block_record_handle, circle.dxf.handle
    table = (
        f"  0\nACAD_TABLE\n  5\nE500\n330\n{ms_h}\n100\nAcDbEntity\n  8\n0\n100\nAcDbBlockReference\n"
        " 10\n0.0\n 20\n100.0\n 30\n0.0\n100\nAcDbTable\n280\n0\n 11\n1.0\n 21\n0.0\n 31\n0.0\n"
        " 90\n0\n 91\n3\n 92\n2\n141\n20.0\n141\n20.0\n141\n20.0\n142\n60.0\n142\n60.0\n"
        + _cell("ITEM") + _cell("VAL")
        + _cell("STALE_999", "F500") + _cell("####", "F502")
        + _cell("SUM") + _cell("$5.00", "F504")
    )
    fields = (
        _field("F500", "E500", "_text", "%<\\_FldIdx 0>%", "STALE_999", children=["F501"])
        + _field("F501", "F500", "AcDiesel", "\\AcDiesel $(+,10,20)", "STALE_999")
        + _field("F502", "E500", "_text", "%<\\_FldIdx 0>%", "####", children=["F503"], value_type=4)
        + _field("F503", "F502", "AcObjProp", '\\AcObjProp Object(%<\\_ObjIdx 0>%).Radius \\f "%lu2%pr2"',
                 "####", refs=[c_h], value_type=4)
        # A formula whose cache AutoCAD formatted with the cells' currency: the cache stays (#1324).
        + _field("F504", "E500", "_text", "%<\\_FldIdx 0>%", "$5.00", children=["F505"])
        + _field("F505", "F504", "AcExpr", "\\AcExpr (2+2)", "$5.00")
    )
    ent_end = txt.index("  0\nENDSEC\n", txt.index("ENTITIES\n"))
    txt = txt[:ent_end] + table + txt[ent_end:]
    obj_end = txt.index("  0\nENDSEC\n", txt.index("OBJECTS\n"))
    path.write_text(txt[:obj_end] + fields + txt[obj_end:], encoding="utf-8")
    return str(path)


@pytest.fixture()
def drawing(tmp_path):
    return build(tmp_path / "table_field.dxf")


def test_inspect_native_table_grid_matches_evaluated_fields(drawing):
    ins = json.loads(run("inspect", drawing, "--json"))["inspect"]
    live = {tuple(f["cell_location"]): f["evaluated_text"] for f in ins["evaluated_fields"]
            if f["host_entity_type"] == "ACAD_TABLE"}
    assert live[(1, 0)] == "30" and live[(1, 1)] == "10.00"
    (table,) = ins["native_tables"]
    assert table["grid"] == LIVE_GRID
    assert not any(t in json.dumps(table) for t in ("STALE_999", "####"))


def test_query_table_cells_show_live_field_values(drawing):
    ents = json.loads(run("query", drawing, "--type", "ACAD_TABLE_CELL", "--limit", "0", "--json"))["entities"]
    assert sorted(e["text"] for e in ents) == sorted(t for row in LIVE_GRID for t in row)


def test_render_labels_show_live_field_values(drawing, tmp_path):
    labels = tmp_path / "labels.json"
    run("render", drawing, "-o", str(tmp_path / "out.png"), "--labels-json", str(labels), "--json")
    texts = [lb["text"] for lb in json.loads(labels.read_text(encoding="utf-8"))["labels"]]
    for want in ("30", "10.00", "$5.00"):
        assert want in texts, texts
    assert "STALE_999" not in texts and "####" not in texts


def test_live_table_field_preserves_windows_paths(tmp_path):
    path = tmp_path / "win_path_field.dxf"
    doc = ezdxf.new("R2010")
    doc.saveas(path)
    txt = path.read_text(encoding="utf-8")
    ms_h = doc.modelspace().block_record_handle
    table = (
        f"  0\nACAD_TABLE\n  5\nE600\n330\n{ms_h}\n100\nAcDbEntity\n  8\n0\n100\nAcDbBlockReference\n"
        " 10\n0.0\n 20\n100.0\n 30\n0.0\n100\nAcDbTable\n280\n0\n 11\n1.0\n 21\n0.0\n 31\n0.0\n"
        " 90\n0\n 91\n1\n 92\n2\n141\n20.0\n142\n120.0\n142\n120.0\n"
        + _cell(r"C:\\New\\Path\\Plan.dwg", "F600")
        + _cell("####", "F602")
    )
    fields = (
        _field("F600", "E600", "_text", "%<\\_FldIdx 0>%", r"C:\\New\\Path\\Plan.dwg", children=["F601"])
        + _field("F601", "F600", "AcDiesel", r"\AcDiesel C:\New\Path\Plan.dwg", r"C:\New\Path\Plan.dwg")
        + _field("F602", "E600", "_text", "%<\\_FldIdx 0>%", "####", children=["F603"])
        + _field("F603", "F602", "AcDiesel", r"\AcDiesel DIR:\PC:\New\Path", r"DIR:\PC:\New\Path")
    )
    ent_end = txt.index("  0\nENDSEC\n", txt.index("ENTITIES\n"))
    txt = txt[:ent_end] + table + txt[ent_end:]
    obj_end = txt.index("  0\nENDSEC\n", txt.index("OBJECTS\n"))
    path.write_text(txt[:obj_end] + fields + txt[obj_end:], encoding="utf-8")

    ins = json.loads(run("inspect", str(path), "--json"))["inspect"]
    (tbl,) = ins["native_tables"]
    assert tbl["grid"] == [[r"C:\New\Path\Plan.dwg", r"DIR:\PC:\New\Path"]], tbl
    ents = json.loads(run("query", str(path), "--type", "ACAD_TABLE_CELL", "--limit", "0", "--json"))["entities"]
    assert sorted(e["text"] for e in ents) == sorted([r"C:\New\Path\Plan.dwg", r"DIR:\PC:\New\Path"])


@pytest.mark.parametrize("with_block_xdict", [False, True])
def test_star_t_block_table_preserves_parity_and_live_values(tmp_path, with_block_xdict):
    path = tmp_path / f"star_t_{int(with_block_xdict)}.dxf"
    doc = ezdxf.new("R2010")
    circle = doc.modelspace().add_circle((0, 0), radius=10.0)
    blk = doc.blocks.new("*T1")
    blk.add_mtext("ITEM", dxfattribs={"insert": (30, -10), "char_height": 3})
    blk.add_mtext("VAL", dxfattribs={"insert": (90, -10), "char_height": 3})
    m_stale = blk.add_mtext("STALE_999", dxfattribs={"insert": (30, -30), "char_height": 3})
    m_hash = blk.add_mtext("####", dxfattribs={"insert": (90, -30), "char_height": 3})
    doc.saveas(path)
    txt = path.read_text(encoding="utf-8")
    ms_h, c_h = doc.modelspace().block_record_handle, circle.dxf.handle
    extra_objs = ""
    if with_block_xdict:
        # Attach standard AutoCAD xdictionary -> ACAD_FIELD on the *T MTEXT entities.
        for mh, xdh, fdh, froot, fkid, ev, code, cache, refs, vt in (
            (m_stale.dxf.handle, "D700", "D701", "F710", "F711", "AcDiesel", "\\AcDiesel $(+,10,20)", "STALE_999", (), 9),
            (m_hash.dxf.handle, "D702", "D703", "F712", "F713", "AcObjProp",
             '\\AcObjProp Object(%<\\_ObjIdx 0>%).Radius \\f "%lu2%pr2"', "####", (c_h,), 4),
        ):
            marker = f"  5\n{mh}\n"
            pos = txt.index(marker)
            ins_at = txt.index("100\nAcDbEntity", pos)
            txt = (
                txt[:ins_at]
                + f"102\n{{ACAD_XDICTIONARY\n360\n{xdh}\n102\n}}\n"
                + txt[ins_at:]
            )
            extra_objs += (
                f"  0\nDICTIONARY\n  5\n{xdh}\n330\n{mh}\n100\nAcDbDictionary\n281\n1\n  3\nACAD_FIELD\n360\n{fdh}\n"
                f"  0\nDICTIONARY\n  5\n{fdh}\n330\n{xdh}\n100\nAcDbDictionary\n281\n1\n  3\nTEXT\n360\n{froot}\n"
                + _field(froot, fdh, "_text", "%<\\_FldIdx 0>%", cache, children=[fkid], value_type=vt)
                + _field(fkid, froot, ev, code, cache, refs=refs, value_type=vt)
            )
    table = (
        f"  0\nACAD_TABLE\n  5\nE700\n330\n{ms_h}\n100\nAcDbEntity\n  8\n0\n100\nAcDbBlockReference\n"
        "  2\n*T1\n 10\n0.0\n 20\n100.0\n 30\n0.0\n100\nAcDbTable\n280\n0\n 11\n1.0\n 21\n0.0\n 31\n0.0\n"
        " 90\n0\n 91\n2\n 92\n2\n141\n20.0\n141\n20.0\n142\n60.0\n142\n60.0\n"
        + _cell("ITEM") + _cell("VAL")
        + _cell("STALE_999", "F700") + _cell("####", "F702")
    )
    fields = (
        _field("F700", "E700", "_text", "%<\\_FldIdx 0>%", "STALE_999", children=["F701"])
        + _field("F701", "F700", "AcDiesel", "\\AcDiesel $(+,10,20)", "STALE_999")
        + _field("F702", "E700", "_text", "%<\\_FldIdx 0>%", "####", children=["F703"], value_type=4)
        + _field("F703", "F702", "AcObjProp", '\\AcObjProp Object(%<\\_ObjIdx 0>%).Radius \\f "%lu2%pr2"',
                 "####", refs=[c_h], value_type=4)
        + extra_objs
    )
    ent_end = txt.index("  0\nENDSEC\n", txt.index("ENTITIES\n"))
    txt = txt[:ent_end] + table + txt[ent_end:]
    obj_end = txt.index("  0\nENDSEC\n", txt.index("OBJECTS\n"))
    path.write_text(txt[:obj_end] + fields + txt[obj_end:], encoding="utf-8")

    ins = json.loads(run("inspect", str(path), "--full", "--json"))["inspect"]
    (tbl,) = ins["native_tables"]
    assert tbl["grid"] == [["ITEM", "VAL"], ["30", "10.00"]], tbl
    assert tbl["cell_count"] == 4, tbl
    assert not any(bad in json.dumps(tbl) for bad in ("STALE_999", "####", "formula_cells")), tbl
    q = json.loads(run("query", str(path), "--type", "ANY_TEXT", "--limit", "0", "--json"))["entities"]
    assert sorted((t["type"], t["text"]) for t in ins["texts"]) == sorted((e["etype"], e["text"]) for e in q)
    labels = tmp_path / f"labels_{int(with_block_xdict)}.json"
    run("render", str(path), "-o", str(tmp_path / f"out_{int(with_block_xdict)}.png"), "--labels-json", str(labels), "--json")
    texts = [lb["text"] for lb in json.loads(labels.read_text(encoding="utf-8"))["labels"]]
    assert "30" in texts and "10.00" in texts, texts
    assert "STALE_999" not in texts and "####" not in texts, texts
