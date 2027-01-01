"""Issue #1360: repeated ATTRIB tags in one INSERT must not lose values silently.

AutoCAD accepts several ATTRIBs with the same tag (ATTDEF only warns). Every read surface keeps
the first value per tag in its map (the rule inspect and the properties panel already used) and
lists every ATTRIB, in order and with its handle, under ``attrib_entries``; the instance list is
marked degraded with ``duplicate_attrib_tags(N)``.
"""
import json
import subprocess
from pathlib import Path

import common
import pytest

ezdxf = pytest.importorskip("ezdxf")

ROWS = [("NAME", "ALICE"), ("NAME", "BOB"), ("REV", "A first"), ("REV", "B second"),
        ("REV", "C for construction")]
FIRST = {"NAME": "ALICE", "REV": "A first"}
REPO = Path(__file__).resolve().parents[1]
PUBLIC = REPO / "tests/fixtures/public_dwgs/blocks_and_tables_-_metric.dwg"


def run(*args):
    return json.loads(subprocess.check_output([common.cad_bin(), *args], timeout=60))


@pytest.fixture(scope="module")
def drawing(tmp_path_factory):
    path = tmp_path_factory.mktemp("dup1360") / "dup.dxf"
    doc = ezdxf.new("R2018")
    doc.blocks.new("REVTB").add_line((0, 0), (10, 0))
    doc.blocks.new("PLAIN").add_line((0, 0), (5, 0))
    msp = doc.modelspace()
    dup = msp.add_blockref("REVTB", (0, 0))
    for i, (tag, value) in enumerate(ROWS):
        dup.add_attrib(tag, value, (0, i))
    plain = msp.add_blockref("PLAIN", (100, 0))
    plain.add_attrib("NAME", "SOLO", (100, 0))
    plain.add_attrib("REV", "Z", (100, 1))
    doc.saveas(path)
    return path


def _split(instances):
    dup = next(i for i in instances if i["block_name"] == "REVTB")
    plain = next(i for i in instances if i["block_name"] == "PLAIN")
    return dup, plain


def _assert_entries(entries, rows):
    assert [(e["tag"], e["value"]) for e in entries] == rows
    handles = [e["handle_hex"] for e in entries]
    assert len(set(handles)) == len(handles) and all(handles)


@pytest.mark.parametrize("verb", ["query", "measure"])
def test_instances_keep_first_value_list_every_entry_and_degrade(drawing, verb):
    res = run(verb, str(drawing), "--instances", "--layout", "Model", "--no-rotate", "--json")
    dup, plain = _split(res["instances"])
    assert dup["attribs"] == FIRST
    _assert_entries(dup["attrib_entries"], ROWS)
    assert plain["attribs"] == {"NAME": "SOLO", "REV": "Z"}
    assert "attrib_entries" not in plain
    assert res["degraded"] is True
    assert "duplicate_attrib_tags(1)" in res["degraded_reasons"]
    hint = res["degraded_hints"][res["degraded_reasons"].index("duplicate_attrib_tags(1)")]
    assert hint["reason_code"] == "duplicate_attrib_tags"
    assert "unclassified" not in [h["reason_code"] for h in res["degraded_hints"]]


def test_instances_without_repeated_tags_stay_undegraded(drawing):
    res = run("query", str(drawing), "--instances", "--block", "PLAIN", "--layout", "Model",
              "--no-rotate", "--json")
    assert [i["block_name"] for i in res["instances"]] == ["PLAIN"]
    assert not any(r.startswith("duplicate_attrib_tags") for r in res.get("degraded_reasons", []))


def test_js_inserts_use_the_same_rule(drawing, tmp_path):
    script = tmp_path / "s.js"
    script.write_text(
        f'const od = cad.open({json.dumps(str(drawing))}, {{ layout: "Model", auto_rotate: false }});\n'
        "const ins = od.inserts(); od.close();\n"
        "return ins.map(i => ({ block: i.block, attrs: i.attrs, entries: i.attrib_entries || null }));\n",
        encoding="utf-8",
    )
    out = run("eval", "--file", str(script), "--workspace", str(drawing.parent))
    rows = {r["block"]: r for r in out["result"]}
    assert rows["REVTB"]["attrs"] == FIRST
    _assert_entries(rows["REVTB"]["entries"], ROWS)
    assert rows["PLAIN"]["entries"] is None


@pytest.mark.skipif(not PUBLIC.exists(), reason="public sample not checked out")
def test_public_title_block_keeps_both_names_and_agrees_with_inspect_order():
    res = run("query", str(PUBLIC), "--instances", "--json")
    tb = next(i for i in res["instances"] if i["handle_hex"] == "14408")
    entries = tb["attrib_entries"]
    names = [e["value"] for e in entries if e["tag"] == "NAME"]
    assert sorted(v for v in names if v) == ["BOB M.", "CORY B."]
    assert tb["attribs"]["NAME"] == names[0]
    assert [e["value"] for e in entries].count("1") == 2
    assert len(entries) == 17
    assert any(r.startswith("duplicate_attrib_tags(") for r in res["degraded_reasons"])
