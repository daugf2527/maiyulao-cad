"""A multi-line MULTILEADER keeps its lines through `decompile` and `d.multileader` (#1338).

`d.multileader` takes the same plain text as `d.mtext`: a line break is stored as `\\P`, and
`\\`, `{`, `}` are escaped. `decompile` reads the text back the same way, so the replayed
leader has the lines of the source instead of one long line.

Every new leader is attached at the middle of its first line (1, AutoCAD's "Middle of top
line", as in its Standard style), not at the middle of the whole text (2): the stored corner is
the top of the text, so only that keeps the lines at the text, and `set` with `value` can change
it to more lines or fewer. For one line both are the same place.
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


MIDDLE_OF_TOP_LINE, MIDDLE_OF_TEXT = 1, 2


def _attachments(ml):
    """The left and right attachment of the entity and of its context, as stored."""
    return (ml.dxf.text_left_attachment_type, ml.dxf.text_right_attachment_type,
            ml.context.left_attachment, ml.context.right_attachment)


def _mleader_handles(binary, drawing):
    out = subprocess.check_output(
        [binary, "query", str(drawing), "--layout", "Model", "--no-rotate", "--type", "MULTILEADER",
         "--json", "--limit", "100000"],
        timeout=120,
    )
    return {e["handle_hex"]: e.get("text") or "" for e in json.loads(out)["entities"]}


def _set_value(binary, src, handle_hex, value):
    snapshot = json.loads(subprocess.check_output(
        [binary, "query", str(src), "--instances", "--limit", "1", "--json"], timeout=120,
    ))["snapshot_version"]
    spec = Path(src).with_name("edit.json")
    spec.write_text(json.dumps({"snapshot_version": snapshot, "operations": [
        {"op": "set", "handle_hex": handle_hex, "value": value}]}), encoding="utf-8")
    out = Path(src).with_name("edited" + Path(src).suffix)
    if out.exists():
        out.unlink()
    run = subprocess.run(
        [binary, "annotate", str(src), "--edit", str(spec), "-o", str(out), "--json"],
        capture_output=True, text=True, timeout=120,
    )
    return json.loads(run.stdout), out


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
    assert _attachments(ml) == (MIDDLE_OF_TOP_LINE,) * 4

    dec = _ok(_eval(binary, tmp_path, _decompile("ml.dxf")))
    assert f"d.multileader([[0, 0]], [20, 10], {json.dumps(value)}, " in dec["code"], dec["code"]

    replay = _ok(_eval(binary, tmp_path, dec["code"] + '\nd.save("replay.dxf"); '
                       + _decompile("replay.dxf").replace("return dec;", "return dec.code;")))
    assert replay == dec["code"], "the round trip must give the same code"
    (replayed,) = ezdxf.readfile(tmp_path / "replay.dxf").modelspace().query("MULTILEADER")
    assert _attachments(replayed) == (MIDDLE_OF_TOP_LINE,) * 4


# Each side gets its own workspace: `d.save` refuses to overwrite a drawing that already exists.
@pytest.mark.parametrize("tips", [[[0, 0]], [[60, 0]]], ids=["text-right", "text-left"])
@pytest.mark.parametrize("value", ["ONE", "A MUCH LONGER FIRST LINE\nTWO\nTHREE"])
def test_set_value_works_on_a_new_multi_line_multileader(tmp_path, tips, value):
    binary = _binary()
    _ok(_eval(binary, tmp_path, (
        'const d = new cad.Drawing({ units: "mm" });'
        f'd.multileader({json.dumps(tips)}, [20, 10], "FIRST\\nSECOND", {{ height: 2.5 }});'
        'return d.save("ml.dxf");'
    )))
    (ml,) = ezdxf.readfile(tmp_path / "ml.dxf").modelspace().query("MULTILEADER")
    assert _attachments(ml) == (MIDDLE_OF_TOP_LINE,) * 4
    (handle,) = _mleader_handles(binary, tmp_path / "ml.dxf")
    result, out = _set_value(binary, tmp_path / "ml.dxf", handle, value)
    assert result.get("ok") is True, result
    assert _mleader_texts(binary, out) == [value]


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


def test_single_line_multileader_keeps_its_place(tmp_path):
    binary = _binary()
    _ok(_eval(binary, tmp_path, (
        'const d = new cad.Drawing({ units: "mm" });'
        'd.multileader([[0, 0]], [20, 10], "NOTE", { height: 2.5 });'
        'return d.save("one.dxf");'
    )))
    (ml,) = ezdxf.readfile(tmp_path / "one.dxf").modelspace().query("MULTILEADER")
    assert ml.context.mtext.default_content == "NOTE"
    # One line: the middle of the first line is the middle of the text, so it sits where it did.
    assert _attachments(ml) == (MIDDLE_OF_TOP_LINE,) * 4
    dec = _ok(_eval(binary, tmp_path, _decompile("one.dxf")))
    assert 'd.multileader([[0, 0]], [20, 10], "NOTE", ' in dec["code"], dec["code"]


# The attachment does not depend on the first text: a one-line leader takes more lines, and a
# leader stored at the middle of its whole text (as `add` did before) still refuses them.
@pytest.mark.parametrize("tips", [[[0, 0]], [[60, 0]]], ids=["text-right", "text-left"])
def test_set_value_adds_lines_to_a_new_single_line_multileader(tmp_path, tips):
    binary = _binary()
    _ok(_eval(binary, tmp_path, (
        'const d = new cad.Drawing({ units: "mm" });'
        f'd.multileader({json.dumps(tips)}, [20, 10], "NOTE", {{ height: 2.5 }});'
        'return d.save("ml.dxf");'
    )))
    (handle,) = _mleader_handles(binary, tmp_path / "ml.dxf")
    result, out = _set_value(binary, tmp_path / "ml.dxf", handle, "FIRST\nSECOND\nTHIRD")
    assert result.get("ok") is True, result
    assert _mleader_texts(binary, out) == ["FIRST\nSECOND\nTHIRD"]
    (edited,) = ezdxf.readfile(out).modelspace().query("MULTILEADER")
    assert edited.context.mtext.default_content == r"FIRST\PSECOND\PTHIRD"
    assert _attachments(edited) == (MIDDLE_OF_TOP_LINE,) * 4

    old = ezdxf.readfile(tmp_path / "ml.dxf")
    (ml,) = old.modelspace().query("MULTILEADER")
    ml.dxf.text_left_attachment_type = ml.dxf.text_right_attachment_type = MIDDLE_OF_TEXT
    ml.context.left_attachment = ml.context.right_attachment = MIDDLE_OF_TEXT
    middle = tmp_path / "middle" / "ml.dxf"
    middle.parent.mkdir()
    old.saveas(middle)
    (handle,) = _mleader_handles(binary, middle)
    result, out = _set_value(binary, middle, handle, "FIRST\nSECOND")
    assert result.get("ok") is False, result
    assert "leader lines" in result.get("message", ""), result
    assert not out.exists()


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

    # Every replayed leader with more than one line is attached at its first line, so a new
    # text keeps the lines at it.
    leaders = ezdxf.readfile(tmp_path / "replay.dxf").modelspace().query("MULTILEADER")
    multi = [ml for ml in leaders if "\\P" in ml.context.mtext.default_content]
    assert len(multi) >= 10
    assert all(_attachments(ml) == (MIDDLE_OF_TOP_LINE,) * 4 for ml in multi), [
        (_attachments(ml), ml.context.mtext.default_content) for ml in multi
        if _attachments(ml) != (MIDDLE_OF_TOP_LINE,) * 4]
    handles = _mleader_handles(binary, tmp_path / "replay.dxf")
    handle = next(h for h, t in handles.items() if t.startswith("EPDM ROOF CONSTRUCTION"))
    result, out = _set_value(binary, tmp_path / "replay.dxf", handle, "EPDM ROOF\nREVISED")
    assert result.get("ok") is True, result
    assert "EPDM ROOF\nREVISED" in _mleader_texts(binary, out)

