"""#1270: a deferred center mark (several LINEs) followed by immediate entities saves in script order."""

import json
import os
import subprocess

import pytest

ezdxf = pytest.importorskip("ezdxf")

BIN = os.environ.get("MAIYULAO_CAD_BIN") or os.environ.get("CAD_BIN")
pytestmark = pytest.mark.skipif(not BIN or not os.path.exists(BIN), reason="CLI binary not built")

HEAD = "const d = new cad.Drawing({ units: 'mm' });\nd.rect(0, 0, 6000, 4000).circle(1500, 2000, 300);\n"


def save(tmp_path, middle, tail="d.line(0, 2000, 6000, 2000);\n"):
    (tmp_path / ".git").mkdir(exist_ok=True)
    script = tmp_path / "draw.js"
    script.write_text(HEAD + middle + "\n" + tail + "d.save('out.dxf');\nreturn 'saved';\n", encoding="utf-8")
    proc = subprocess.run(
        [BIN, "eval", "--file", str(script), "--workspace", str(tmp_path), "--json"],
        capture_output=True, text=True, timeout=60, check=False,
    )
    data = json.loads(proc.stdout or "{}")
    assert data.get("ok") is True, data
    out = tmp_path / "out.dxf"
    assert out.exists()
    return [(e.dxftype(), e) for e in ezdxf.readfile(out).modelspace()]


def is_last_line(e):
    return e.dxftype() == "LINE" and tuple(e.dxf.start)[:2] == (0, 2000) and tuple(e.dxf.end)[:2] == (6000, 2000)


@pytest.mark.parametrize("size, lines", [(-60, 6), (60, 2)])
def test_center_mark_between_immediates_keeps_script_order(tmp_path, size, lines):
    ents = save(tmp_path, f"d.centerMark([1500, 2000], {{ radius: 300, size: {size} }});")
    kinds = [k for k, _ in ents]
    assert kinds == ["LWPOLYLINE", "CIRCLE", *["LINE"] * lines, "LINE"], kinds
    # All center-mark lines sit together before the last immediate line.
    assert is_last_line(ents[-1][1])
    assert not any(is_last_line(e) for _, e in ents[2:-1])


def test_dimension_first_and_center_mark_last_still_saves(tmp_path):
    ents = save(
        tmp_path,
        "d.linearDim([0,0],[6000,0],{offset:-500});\nd.line(0, 100, 6000, 100);",
        tail="d.centerMark([1500, 2000], { radius: 300, size: -60 });\n",
    )
    kinds = [k for k, _ in ents]
    assert kinds == ["LWPOLYLINE", "CIRCLE", "DIMENSION", "LINE", *["LINE"] * 6], kinds


def test_single_handle_dimension_between_immediates_unchanged(tmp_path):
    ents = save(tmp_path, "d.linearDim([0,0],[6000,0],{offset:-500});")
    assert [k for k, _ in ents] == ["LWPOLYLINE", "CIRCLE", "DIMENSION", "LINE"]
    assert is_last_line(ents[-1][1])
