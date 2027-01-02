"""#1752: overlapping duplicate INSERTs follow the measured or audited layout.

`measure --layout <sheet>` and `audit --layout <sheet>` report the stacks drawn on that sheet
(never Model's), and a stack of one evaluated dynamic-block variant (`*U<n>`) counts as one.
"""

import json
import os
import subprocess
from pathlib import Path

import pytest

ezdxf = pytest.importorskip("ezdxf")

REPO = Path(__file__).resolve().parents[1]


def cad_bin() -> str:
    env_bin = os.environ.get("MAIYULAO_CAD_BIN") or os.environ.get("CAD_BIN")
    if env_bin:
        return env_bin
    root = REPO / "rust/cadpeek_rs/target"
    return str(max(root.glob("*/maiyulao-cad"), key=lambda p: p.stat().st_mtime_ns))


def run(*args):
    proc = subprocess.run(
        [cad_bin(), *map(str, args), "--json"], capture_output=True, text=True, timeout=120
    )
    assert proc.returncode == 0, proc.stderr[:800]
    return json.loads(proc.stdout)


def attach_xdict(txt: str, owner: str, xdict: str) -> str:
    marker = f"  5\n{owner}\n"
    at = txt.index(marker) + len(marker)
    return txt[:at] + f"102\n{{ACAD_XDICTIONARY\n360\n{xdict}\n102\n}}\n" + txt[at:]


def build(path: Path, with_model_valves: bool) -> dict:
    """VALVE stacked on Layout1 at (20, 20), optionally also in Model at (10, 10), and two
    copies of the evaluated dynamic variant `*U1` (of DOOR) stacked in Model at (50, 50)."""
    doc = ezdxf.new("R2010")
    doc.blocks.new("VALVE").add_circle((0, 0), 5.0)
    door = doc.blocks.new("DOOR")
    door.add_line((0, 0), (10, 0))
    doc.blocks.new("*U1").add_line((0, 0), (10, 0))
    msp = doc.modelspace()
    model = [msp.add_blockref("VALVE", (10, 10)).dxf.handle for _ in range(2)] if with_model_valves else []
    doors = [msp.add_blockref("*U1", (50, 50)).dxf.handle for _ in range(2)]
    psp = doc.layout("Layout1")
    paper = [psp.add_blockref("VALVE", (20, 20)).dxf.handle for _ in range(2)]
    doc.saveas(path)
    txt = path.read_text(encoding="utf-8")
    dh = door.block_record_handle
    txt = attach_xdict(txt, dh, "D100")
    txt = attach_xdict(txt, doors[0], "D200")
    txt = attach_xdict(txt, doors[1], "D300")
    objects_end = txt.index("  0\nENDSEC\n", txt.index("OBJECTS\n"))
    extra = (
        f"  0\nDICTIONARY\n  5\nD100\n330\n{dh}\n100\nAcDbDictionary\n281\n1\n"
        "  3\nACAD_ENHANCEDBLOCK\n350\nD101\n"
        "  0\nACAD_EVALUATION_GRAPH\n  5\nD101\n330\nD100\n100\nAcDbEvalGraph\n 96\n0\n 97\n0\n"
    )
    for xdict, data, insert in (("D200", "D201", doors[0]), ("D300", "D301", doors[1])):
        extra += (
            f"  0\nDICTIONARY\n  5\n{xdict}\n330\n{insert}\n100\nAcDbDictionary\n281\n1\n"
            f"  3\nAcDbBlockRepresentation\n350\n{data}\n"
            f"  0\nACDB_BLOCKREPRESENTATION_DATA\n  5\n{data}\n330\n{xdict}\n"
            f"100\nAcDbBlockRepresentationData\n 70\n1\n340\n{dh}\n"
        )
    path.write_text(txt[:objects_end] + extra + txt[objects_end:], encoding="utf-8")
    return {"model": model, "doors": doors, "paper": paper}


@pytest.fixture(scope="module", params=[True, False], ids=["with_model_valves", "paper_only"])
def drawing(request, tmp_path_factory):
    path = tmp_path_factory.mktemp("dups1752") / "stacks.dxf"
    return path, build(path, request.param)


def dup_pairs(res):
    return {
        (d["block_name"], d["original_handle"], d["duplicate_handle"])
        for d in res["overlapping_block_duplicates"]["items"]
    }


def test_dynamic_variant_pair_is_the_precondition(drawing):
    path, h = drawing
    res = run("measure", path, "--layout", "Model", "--no-rotate")
    doors = [v for v in res.get("dynamic_bom_variants") or [] if v["canonical_block_name"] == "DOOR"]
    assert doors and doors[0]["count"] == 2, res.get("dynamic_bom_variants")
    assert set(doors[0]["insert_handles"]) == set(h["doors"])


def test_measure_counts_each_layouts_own_stacks(drawing):
    path, h = drawing
    sheet = run("measure", path, "--layout", "Layout1", "--no-rotate")
    assert sheet["total_inserts"] == 2
    assert sheet["overlapping_block_duplicates_count"] == 1
    model = run("measure", path, "--layout", "Model", "--no-rotate")
    # The `*U1` pair, plus the VALVE pair when Model has one.
    assert model["overlapping_block_duplicates_count"] == 1 + (len(h["model"]) > 0)
    every = run("measure", path, "--layout", "all", "--no-rotate")
    assert every["overlapping_block_duplicates_count"] == 2 + (len(h["model"]) > 0)


def test_audit_layout_reports_that_layouts_stacks(drawing):
    path, h = drawing
    sheet = run("audit", path, "--layout", "Layout1", "--no-rotate")
    assert sheet["overlapping_block_duplicates"]["count"] == 1
    assert dup_pairs(sheet) == {("VALVE", h["paper"][0], h["paper"][1])}
    model = run("audit", path, "--layout", "Model", "--no-rotate")
    expected = {("DOOR", h["doors"][0], h["doors"][1])}
    if h["model"]:
        expected.add(("VALVE", h["model"][0], h["model"][1]))
    assert dup_pairs(model) == expected
    assert model["overlapping_block_duplicates"]["count"] == len(expected)
