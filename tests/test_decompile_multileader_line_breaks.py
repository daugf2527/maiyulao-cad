"""A multi-line MULTILEADER keeps its lines through `decompile` and `d.multileader` (#1338).

`d.multileader` takes the same plain text as `d.mtext`: a line break is stored as `\\P`, and
`\\`, `{`, `}` are escaped. `decompile` reads the text back the same way, so the replayed
leader has the lines of the source instead of one long line.
"""

import json
import os
from pathlib import Path
import subprocess

import pytest

ezdxf = pytest.importorskip("ezdxf")

REPO_ROOT = Path(__file__).resolve().parents[1]
SAMPLE = REPO_ROOT / "tests" / "fixtures" / "annotations" / "architectural_-_annotation_scaling_and_multileaders.dwg"


def _binary():
    configured = os.environ.get("MAIYULAO_CAD_BIN")
    if configured:
        return str(Path(configured).resolve())
    target = REPO_ROOT / "rust" / "cadpeek_rs" / "target"
    for profile in ("debug", "release"):
        name = "maiyulao-cad.exe" if os.name == "nt" else "maiyulao-cad"
        native = target / profile / name
        if native.is_file():
            return str(native)
    pytest.skip("Build the CLI or set MAIYULAO_CAD_BIN")


def _eval(binary, workspace, code):
    # A decompiled drawing is too long for one command-line argument.
    script = Path(workspace) / "script.js"
    script.write_text(code, encoding="utf-8")
    out = subprocess.run(
        [binary, "eval", "--workspace", str(workspace), "--file", str(script), "--json"],
        capture_output=True, text=True, timeout=120,
    )
    return json.loads(out.stdout)


def _ok(payload):
    assert payload.get("ok", True) is not False, payload
    return payload["result"]


def _mleader_texts(binary, drawing):
    out = subprocess.check_output(
        [binary, "query", str(drawing), "--layout", "Model", "--no-rotate", "--type", "MULTILEADER",
         "--json", "--limit", "100000"],
        timeout=120,
    )
    return [e.get("text") or "" for e in json.loads(out)["entities"]]


def _decompile(name):
    return (
        f'const doc = cad.open("{name}", {{ layout: "Model", auto_rotate: false }});'
        "const dec = doc.decompile(); doc.close(); return dec;"
    )


def test_multileader_writes_line_breaks_and_escapes_like_mtext(tmp_path):
    binary = _binary()
    value = "Line 1\nLine 2 {x} C:\\tmp"
    _ok(_eval(binary, tmp_path, (
        'const d = new cad.Drawing({ units: "mm" });'
        f"d.multileader([[0, 0]], [20, 10], {json.dumps(value)}, {{ height: 2.5 }});"
        f"d.mtext(0, 40, {json.dumps(value)}, {{ height: 2.5, width: 0 }});"
        'return d.save("ml.dxf");'
    )))
    doc = ezdxf.readfile(tmp_path / "ml.dxf")
    (ml,) = doc.modelspace().query("MULTILEADER")
    (mt,) = doc.modelspace().query("MTEXT")
    assert ml.context.mtext.default_content == r"Line 1\PLine 2 \{x\} C:\\tmp"
    assert ml.context.mtext.default_content == mt.text
    assert _mleader_texts(binary, tmp_path / "ml.dxf") == ["Line 1\nLine 2 {x} C:\\tmp"]

    dec = _ok(_eval(binary, tmp_path, _decompile("ml.dxf")))
    assert f"d.multileader([[0, 0]], [20, 10], {json.dumps(value)}, " in dec["code"], dec["code"]

    replay = _ok(_eval(binary, tmp_path, dec["code"] + '\nd.save("replay.dxf"); '
                       + _decompile("replay.dxf").replace("return dec;", "return dec.code;")))
    assert replay == dec["code"], "the round trip must give the same code"


@pytest.mark.parametrize(
    "value",
    ["", "   ", "\n\n", "A\tB", "A\rB", "A\x07B"],
)
def test_multileader_still_refuses_empty_or_control_text(tmp_path, value):
    binary = _binary()
    payload = _eval(binary, tmp_path, (
        'const d = new cad.Drawing({ units: "mm" });'
        f"d.multileader([[0, 0]], [20, 10], {json.dumps(value)}, {{ height: 2.5 }});"
        'return d.save("bad.dxf");'
    ))
    assert payload.get("ok") is False, payload
    assert not (tmp_path / "bad.dxf").exists()


def test_multileader_still_refuses_a_tip_on_the_text_point(tmp_path):
    payload = _eval(_binary(), tmp_path, (
        'const d = new cad.Drawing({ units: "mm" });'
        'd.multileader([[20, 10]], [20, 10], "A\\nB", { height: 2.5 });'
        'return d.save("bad.dxf");'
    ))
    assert payload.get("ok") is False, payload


def test_single_line_multileader_is_unchanged(tmp_path):
    binary = _binary()
    _ok(_eval(binary, tmp_path, (
        'const d = new cad.Drawing({ units: "mm" });'
        'd.multileader([[0, 0]], [20, 10], "NOTE", { height: 2.5 });'
        'return d.save("one.dxf");'
    )))
    (ml,) = ezdxf.readfile(tmp_path / "one.dxf").modelspace().query("MULTILEADER")
    assert ml.context.mtext.default_content == "NOTE"
    dec = _ok(_eval(binary, tmp_path, _decompile("one.dxf")))
    assert 'd.multileader([[0, 0]], [20, 10], "NOTE", ' in dec["code"], dec["code"]


@pytest.mark.skipif(not SAMPLE.is_file(), reason="annotation sample not checked out")
def test_real_multi_line_multileaders_keep_their_lines_after_replay(tmp_path):
    binary = _binary()
    src = tmp_path / "src.dwg"
    src.write_bytes(SAMPLE.read_bytes())
    source = [t for t in _mleader_texts(binary, src) if "\n" in t]
    assert len(source) >= 10, source

    dec = _ok(_eval(binary, tmp_path, _decompile("src.dwg")))
    skipped = dec["loss_report"]["skipped_by_type"]
    # The three MULTILEADERs without text (block content) stay skipped as before.
    assert skipped.get("MultiLeader(invalid_text)", 0) <= 3, skipped
    assert "MultiLeader(formatted_text)" not in skipped, skipped

    _ok(_eval(binary, tmp_path, dec["code"] + '\nreturn d.save("replay.dxf");'))
    replayed = _mleader_texts(binary, tmp_path / "replay.dxf")
    lines = sorted(t.splitlines() for t in replayed)
    for text in source:
        assert text.splitlines() in lines, (text, [t for t in replayed if "\n" in t])
    epdm = [t for t in replayed if t.startswith("EPDM ROOF CONSTRUCTION")]
    assert epdm and all(t.count("\n") >= 6 for t in epdm), epdm
