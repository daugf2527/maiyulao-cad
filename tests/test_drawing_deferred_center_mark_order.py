"""#1270: a deferred center mark (several LINEs) saves in script order and counts each line against max_entities."""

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



def run_eval(tmp_path, body):
    (tmp_path / ".git").mkdir(exist_ok=True)
    script = tmp_path / "probe.js"
    script.write_text(body, encoding="utf-8")
    proc = subprocess.run(
        [BIN, "eval", "--file", str(script), "--workspace", str(tmp_path), "--json"],
        capture_output=True, text=True, timeout=60, check=False,
    )
    data = json.loads(proc.stdout or "{}")
    assert data.get("ok") is True, data
    return data["result"]


def test_dwg_readback_and_receipts_keep_center_mark_lines_together(tmp_path):
    # DWG writes the same Model order, and the receipt rows follow it with each mark's lines in one run.
    rows = run_eval(
        tmp_path,
        HEAD
        + "d.centerMark([1500, 2000], { radius: 300, size: -60, id: 'cm' });\n"
        + "d.line(0, 2000, 6000, 2000);\n"
        + "return d.save('out.dwg', { include_entities: true }).entities;\n",
    )
    assert [r["index"] for r in rows] == [0, 1, *[2] * 6, 3]
    assert [r["id"] for r in rows[2:8]] == [f"cm.{k}" for k in range(6)]
    assert [r["etype"] for r in rows] == ["LWPOLYLINE", "CIRCLE", *["LINE"] * 7]
    model = run_eval(tmp_path, "return cad.open('out.dwg').rawEntities({ limit: 50 }).map(e => e.handle);")
    assert model == [r["handle_hex"] for r in rows]


def test_center_mark_inside_block_is_not_counted_in_model(tmp_path):
    # Cross-block control: the block's six lines stay in the block; only Model handles are reordered.
    rows = run_eval(
        tmp_path,
        "const d = new cad.Drawing({ units: 'mm' });\n"
        "d.block('B', b => { b.circle(0, 0, 10); b.centerMark([0, 0], { radius: 10, size: -2 }); });\n"
        "d.rect(0, 0, 100, 100);\n"
        "d.centerMark([20, 20], { radius: 5, size: -1 });\n"
        "d.insert('B', [50, 50]);\n"
        "d.line(0, 0, 100, 100);\n"
        "return d.save('out.dxf', { include_entities: true }).entities;\n",
    )
    assert [r["index"] for r in rows] == [0, *[1] * 6, 2, 3]
    doc = ezdxf.readfile(tmp_path / "out.dxf")
    assert [e.dxf.handle for e in doc.modelspace()] == [r["handle_hex"] for r in rows]
    assert [e.dxftype() for e in doc.blocks.get("B")] == ["CIRCLE", *["LINE"] * 6]


def eval_raw(tmp_path, body):
    (tmp_path / ".git").mkdir(exist_ok=True)
    script = tmp_path / "limit.js"
    script.write_text(body, encoding="utf-8")
    proc = subprocess.run(
        [BIN, "eval", "--file", str(script), "--workspace", str(tmp_path), "--json"],
        capture_output=True, text=True, timeout=60, check=False,
    )
    return json.loads(proc.stdout or "{}")


def limited(max_entities, size, mark_first=False):
    mark = f"d.centerMark([0, 0], {{ radius: 300, size: {size} }});\n"
    line = "d.line(0, 0, 10, 0);\n"
    return (
        f"const d = new cad.Drawing({{ units: 'mm', max_entities: {max_entities} }});\n"
        + (mark + line if mark_first else line + mark)
        + "return d.save('out.dxf').entities_created;\n"
    )


@pytest.mark.parametrize("mark_first", [False, True])
@pytest.mark.parametrize("max_entities, size", [(3, 60), (7, -60)])
def test_center_mark_exactly_at_max_entities_saves(tmp_path, max_entities, size, mark_first):
    # The limit reserves the lines a mark draws, not six for every mark.
    data = eval_raw(tmp_path, limited(max_entities, size, mark_first))
    assert data.get("ok") is True, data
    assert data["result"] == max_entities
    assert len(ezdxf.readfile(tmp_path / "out.dxf").modelspace()) == max_entities


@pytest.mark.parametrize("mark_first", [False, True])
@pytest.mark.parametrize("max_entities, size", [(2, 60), (6, -60)])
def test_center_mark_one_over_max_entities_is_refused_at_push(tmp_path, max_entities, size, mark_first):
    # Size and radius are known when pushed, so push refuses the session before save
    # builds it, whether the line comes before the deferred mark or after it.
    data = eval_raw(tmp_path, limited(max_entities, size, mark_first))
    assert data.get("ok") is False, data
    assert data.get("message") == f"drawing exceeds max_entities ({max_entities})", data
    assert not (tmp_path / "out.dxf").exists()


@pytest.mark.parametrize("max_entities, ok", [(3, False), (7, True)])
def test_center_mark_of_circle_is_counted_by_save(tmp_path, max_entities, ok):
    # With the radius taken from `of`, push counts only the two mark lines; save,
    # which resolves the radius, counts the four center lines too.
    data = eval_raw(
        tmp_path,
        f"const d = new cad.Drawing({{ units: 'mm', max_entities: {max_entities} }});\n"
        "d.circle(0, 0, 300, { id: 'c' });\n"
        "d.centerMark('c', { size: -60 });\n"
        "return d.save('out.dxf').entities_created;\n",
    )
    assert data.get("ok") is ok, data
    if ok:
        assert data["result"] == max_entities
        assert len(ezdxf.readfile(tmp_path / "out.dxf").modelspace()) == max_entities
    else:
        assert data.get("message") == f"entities[1]: maximum {max_entities} generated Model entities (script line 3)", data
        assert not (tmp_path / "out.dxf").exists()
