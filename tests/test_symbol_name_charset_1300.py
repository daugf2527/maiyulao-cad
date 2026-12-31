"""Drawing and decompile replay use the spec_audit symbol-name charset (#1300).

`spec_audit` refuses an apostrophe (and comma) in extended symbol-table names.
`cad.Drawing` must not create such a layer/block, and decompiled code must
rename them so the replayed file passes `audit --spec` with no symbol finding.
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


def _eval(binary, workspace, code):
    out = subprocess.run(
        [binary, "eval", "--workspace", str(workspace), "--code", code, "--json"],
        capture_output=True, text=True, timeout=120,
    )
    return json.loads(out.stdout)


def _symbol_findings(binary, drawing):
    out = subprocess.run(
        [binary, "audit", str(drawing), "--spec", "--json"],
        capture_output=True, text=True, timeout=120,
    )
    report = json.loads(out.stdout)["spec_audit"]
    return [f for f in report["findings"] if f["code"].startswith("symbol_name")]


@pytest.mark.parametrize("name", ["Owner's", "A,B", "A'B,C"])
def test_drawing_refuses_layer_and_block_names_spec_audit_rejects(tmp_path, name):
    binary = _binary()
    lit = json.dumps(name)
    # Drawing calls are checked when the document is built, i.e. at save.
    got = _eval(binary, tmp_path,
                f"const d = new cad.Drawing(); d.layer({lit}, {{ color: 1 }});"
                f"d.line(0, 0, 1, 1, {{ layer: {lit} }}); return d.save('bad_layer.dxf').ok;")
    assert got.get("ok") is False and "invalid layer" in got["message"], got
    got = _eval(binary, tmp_path,
                f"const d = new cad.Drawing(); d.block({lit}, (b) => {{ b.line(0, 0, 1, 1); }});"
                f"d.line(0, 0, 1, 1); return d.save('bad_block.dxf').ok;")
    assert got.get("ok") is False, got
    assert not (tmp_path / "bad_layer.dxf").exists() and not (tmp_path / "bad_block.dxf").exists()


@pytest.mark.parametrize("name", ["云 墙-1", "A-WALL 2", "$PLAN_01", "#1 (B)"])
def test_drawing_keeps_legal_extended_names(tmp_path, name):
    binary = _binary()
    lit = json.dumps(name)
    code = (f"const d = new cad.Drawing(); d.layer({lit}, {{ color: 1 }});"
            f"d.block({lit}, (b) => {{ b.line(0, 0, 1, 1); }});"
            f"d.insert({lit}, 0, 0, {{ layer: {lit} }}); return d.save('ok.dxf').ok;")
    got = _eval(binary, tmp_path, code)
    assert got.get("result") is True, got
    assert _symbol_findings(binary, tmp_path / "ok.dxf") == []


def test_apostrophe_still_allowed_in_attdef_tags_and_batch_ids(tmp_path):
    binary = _binary()
    code = """
const d = new cad.Drawing();
d.block("TAGS", (b) => { b.attdef("OWNER'S", 0, 0, { height: 1 }); b.line(0, 0, 1, 1); });
d.insert("TAGS", 0, 0, { attributes: { "OWNER'S": "x" } });
return d.save("tags.dxf").ok;
"""
    got = _eval(binary, tmp_path, code)
    assert got.get("result") is True, got


def test_decompile_replay_renames_illegal_layer_and_block_names(tmp_path):
    binary = _binary()
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    for i, name in enumerate(["Owner's", "A,B", "A_B", "云 墙-1", "$X#1"]):
        doc.layers.add(name)
        msp.add_line((0, i), (10, i), dxfattribs={"layer": name})
    doc.blocks.new("Bob's").add_line((0, 0), (1, 1))
    msp.add_blockref("Bob's", (5, 5), dxfattribs={"layer": "Owner's"})
    doc.saveas(tmp_path / "source.dxf")
    assert len(_symbol_findings(binary, tmp_path / "source.dxf")) >= 3

    dec = _eval(binary, tmp_path, 'return cad.open("source.dxf").decompile();')["result"]
    code = dec["code"]
    for want in ['d.layer("Owner_s"', 'd.layer("A_B"', 'd.layer("A_B_2"', 'd.layer("云 墙-1"',
                 'd.layer("$X#1"', 'd.block("Bob_s"', 'd.insert("Bob_s"']:
        assert want in code, (want, code)
    assert "Owner's" not in code and "Bob's" not in code and '"A,B"' not in code, code
    saved = _eval(binary, tmp_path, code + '\nreturn d.save("copy.dxf").ok;')
    assert saved.get("result") is True, saved
    assert _symbol_findings(binary, tmp_path / "copy.dxf") == []
