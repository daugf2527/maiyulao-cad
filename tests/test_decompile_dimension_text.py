"""Decompiled DIMENSION code keeps the text a dimension shows and where (#1260).

The text override (DXF 1) and the text middle point (DXF 11, 70 bit 128) are
written into the `d.raw` call, so the replayed copy shows the same text at the
same place. Replay sets its Standard dimension style from `dimension_height`
alone: a source Standard with the sizes that option gives is rebuilt by writing
it, and a dimension on any other style, or on a Standard (or DSTYLE override)
replay draws differently, is counted in `loss_report` rather than silently
dropped.
"""

import json
import os
from pathlib import Path
import re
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
    payload = json.loads(out.stdout)
    assert payload.get("ok", True) is not False, payload
    return payload["result"]


_READ = """
const c = cad.open(%s, { layout: "Model", auto_rotate: false });
const dec = c.decompile();
const dims = c.dimensions();
c.close();
return { code: dec.code, loss: dec.loss_report, entities: dec.entities, dims };
"""


def _read(binary, workspace, name):
    return _eval(binary, workspace, _READ % json.dumps(name))


# The DIMSTYLE variables `same_dimension_sizes` compares.
_SIZE_VARS = ("dimtxt", "dimscale", "dimasz", "dimexe", "dimexo", "dimcen", "dimgap", "dimzin", "dimdec", "dimadec")


def _replay_standard(binary, workspace, h):
    """The Standard dimension style `cad.Drawing({ dimension_height: h })` writes."""
    code = 'const d = new cad.Drawing({ units: "mm", dimension_height: %r });\nd.line(0, 0, 1, 0);\nreturn d.save("std.dxf").ok;' % h
    assert _eval(binary, workspace, code) is True
    std = ezdxf.readfile(workspace / "std.dxf").dimstyles.get("Standard")
    return {k: std.dxf.get(k) for k in _SIZE_VARS}


def _set_standard(doc, values):
    std = doc.dimstyles.get("Standard")
    for k, v in values.items():
        std.dxf.set(k, v)


def _drawing_opts(code):
    """The options of the `new cad.Drawing` the code starts with."""
    m = re.fullmatch(r'const d = new cad\.Drawing\(\{ units: "[a-z]+"(?:, dimension_height: ([^ ]+))? \}\);', code.splitlines()[0])
    assert m, code
    return {"dimension_height": None if m[1] is None else float(m[1])}


def _text_fields(result):
    keys = ("subtype", "from", "to", "text_override", "text_middle_point")
    rows = [{k: e.get(k) for k in keys} for e in result["entities"] if e.get("type") == "dimension"]
    return sorted(rows, key=lambda r: json.dumps(r["from"]))


def _source(tmp_path, k, ox, oy, standard):
    def p(x, y):
        return (ox + k * x, oy + k * y)

    # ezdxf draws with its own EZDXF style unless told otherwise.
    doc = ezdxf.new("R2010", setup=True)
    _set_standard(doc, standard)
    msp = doc.modelspace()
    dim = msp.add_linear_dim(base=p(10, 5), p1=p(0, 0), p2=p(20, 0), text="ABC", dimstyle="Standard")
    dim.set_location(p(10, 5.8333))
    dim.render()
    msp.add_linear_dim(base=p(10, -30), p1=p(0, -40), p2=p(20, -40), text="<> TYP", dimstyle="Standard").render()
    msp.add_radius_dim(center=p(50, 50), radius=5 * k, angle=30, text="R-X", dimstyle="Standard").render()
    msp.add_linear_dim(base=p(10, 70), p1=p(0, 60), p2=p(20, 60), dimstyle="Standard").render()
    doc.saveas(tmp_path / "source.dxf")


@pytest.mark.parametrize(("k", "ox", "oy"), [(1e-3, 0.05, 0.0), (1.0, 0.0, 0.0), (1e3, 1e6, -2e5)],
                         ids=["tiny", "unit", "large-far"])
def test_dimension_text_and_its_place_survive_the_round_trip(tmp_path, k, ox, oy):
    binary = _binary()
    h = 2.5 * k
    _source(tmp_path, k, ox, oy, _replay_standard(binary, tmp_path, h))
    src = _read(binary, tmp_path, "source.dxf")
    assert src["loss"]["skipped_count"] == 0, src["loss"]
    assert src["loss"]["lossy"] is False, src["loss"]
    assert _drawing_opts(src["code"]) == {"dimension_height": h}, src["code"]
    assert sum("text_override:" in line for line in src["code"].splitlines()) == 3, src["code"]
    assert _eval(binary, tmp_path, src["code"] + '\nreturn d.save("copy.dxf").ok;') is True
    copy = _read(binary, tmp_path, "copy.dxf")
    assert copy["loss"]["lossy"] is False and _drawing_opts(copy["code"]) == {"dimension_height": h}, copy

    # The measured value itself follows the drawing's units and Standard style,
    # which this does not cover; the text around it must come back as written.
    for r in (src, copy):
        texts = sorted(d["display_text"] for d in r["dims"])
        assert "ABC" in texts and "R-X" in texts, r["dims"]
        assert sum(t.endswith(" TYP") for t in texts) == 1, r["dims"]
    before, after = _text_fields(src), _text_fields(copy)
    assert [b["text_override"] for b in before] == [a["text_override"] for a in after]
    tol = 1e-9 * (abs(ox) + abs(oy) + 100 * k)
    for b, a in zip(before, after):
        if b["text_middle_point"] is None:
            continue
        assert a["text_middle_point"] == pytest.approx(b["text_middle_point"], abs=tol), (b, a)
    placed = [b for b in before if b["text_override"] == "ABC"][0]
    assert placed["text_middle_point"] == pytest.approx([ox + 10 * k, oy + 5.8333 * k], abs=tol)


def test_a_dimension_style_replay_cannot_rebuild_is_counted_as_lost(tmp_path):
    binary = _binary()
    doc = ezdxf.new("R2010", setup=True)
    _set_standard(doc, _replay_standard(binary, tmp_path, 2.5))
    doc.dimstyles.new("BIG").dxf.dimtxt = 5
    msp = doc.modelspace()
    msp.add_linear_dim(base=(10, -30), p1=(0, -40), p2=(20, -40), dimstyle="BIG").render()
    msp.add_linear_dim(base=(10, 5), p1=(0, 0), p2=(20, 0), dimstyle="Standard").render()
    doc.saveas(tmp_path / "source.dxf")

    src = _read(binary, tmp_path, "source.dxf")
    loss = src["loss"]
    assert loss["skipped_by_type"] == {"DIMENSION_STYLE": 1}, loss
    assert loss["lossy"] is True and loss["emitted_entity_count"] == 2, loss
    styles = [e.get("style") for e in src["entities"] if e.get("type") == "dimension"]
    assert sorted(styles, key=str) == ["BIG", None], src["entities"]
    # Both still replay; the style is the only thing given up.
    assert _eval(binary, tmp_path, src["code"] + '\nreturn d.save("copy.dxf").ok;') is True


@pytest.mark.parametrize(
    ("var", "value"),
    [("dimtxt", 2.5), ("dimscale", 100.0), ("dimdec", 4), ("dimgap", 0.625), ("dimasz", 2.5)],
)
def test_a_standard_replay_draws_differently_is_counted_as_lost(tmp_path, var, value):
    binary = _binary()
    standard = _replay_standard(binary, tmp_path, 1.75)
    assert standard[var] != value, standard
    doc = ezdxf.new("R2010", setup=True)
    _set_standard(doc, {**standard, var: value})
    msp = doc.modelspace()
    msp.add_linear_dim(base=(10, 5), p1=(0, 0), p2=(20, 0), dimstyle="Standard").render()
    msp.add_radius_dim(center=(50, 50), radius=5, angle=30, dimstyle="Standard").render()
    doc.saveas(tmp_path / "source.dxf")

    src = _read(binary, tmp_path, "source.dxf")
    loss = src["loss"]
    assert loss["skipped_by_type"] == {"DIMENSION_STYLE": 2}, loss
    assert loss["lossy"] is True and loss["emitted_entity_count"] == 2, loss
    # Nothing claims to rebuild a Standard replay cannot give back.
    assert _drawing_opts(src["code"]) == {"dimension_height": None}, src["code"]
    assert _eval(binary, tmp_path, src["code"] + '\nreturn d.save("copy.dxf").ok;') is True


def test_a_dstyle_override_on_standard_is_counted_only_where_it_is(tmp_path):
    binary = _binary()
    doc = ezdxf.new("R2010", setup=True)
    _set_standard(doc, _replay_standard(binary, tmp_path, 1.75))
    msp = doc.modelspace()
    msp.add_linear_dim(base=(10, 5), p1=(0, 0), p2=(20, 0), dimstyle="Standard", override={"dimtxt": 5.0}).render()
    msp.add_linear_dim(base=(10, 35), p1=(0, 30), p2=(20, 30), dimstyle="Standard").render()
    doc.saveas(tmp_path / "source.dxf")

    src = _read(binary, tmp_path, "source.dxf")
    loss = src["loss"]
    assert loss["skipped_by_type"] == {"DIMENSION_STYLE": 1}, loss
    assert loss["emitted_entity_count"] == 2, loss
    # The other dimension still gets the file's Standard back.
    assert _drawing_opts(src["code"]) == {"dimension_height": 1.75}, src["code"]
