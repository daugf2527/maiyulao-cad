"""`diff --layout auto` chooses its layout as `measure` / `audit` do (Scheme A, #1351).

A drawing saved on a sheet tab (`$TILEMODE=0`) holds its design in Model; the sheet's own top
level is only VIEWPORTs and a title block. The default diff compares Model and says why, and an
explicit `--layout <sheet>` still compares that sheet.
"""
import json
import shutil
import subprocess
from pathlib import Path

import common
import pytest

ezdxf = pytest.importorskip("ezdxf")

ROOT = Path(__file__).resolve().parents[1]
PUBLIC = ROOT / "tests" / "fixtures" / "public_dwgs" / "blocks_and_tables_-_metric.dwg"


def cli(*args, cwd=None):
    out = subprocess.run([common.cad_bin(), *map(str, args), "--json"], cwd=cwd,
                         capture_output=True, text=True, timeout=60, check=False)
    assert out.returncode == 0, (out.stdout[-2000:], out.stderr[-2000:])
    return json.loads(out.stdout)


def sheet_drawing(path, model_layer, border_layer="FRAME"):
    doc = ezdxf.new("R2013")
    doc.header["$TILEMODE"] = 0
    if model_layer is not None:
        doc.modelspace().add_line((0, 0), (40, 0), dxfattribs={"layer": model_layer})
    doc.layouts.get("Layout1").add_lwpolyline(
        [(0, 0), (841, 0), (841, 594), (0, 594)], close=True, dxfattribs={"layer": border_layer})
    doc.saveas(path)
    return path


def test_default_diff_reports_a_model_edit_of_a_drawing_saved_on_its_sheet(tmp_path):
    a = sheet_drawing(tmp_path / "a.dxf", "Deck")
    b = sheet_drawing(tmp_path / "b.dxf", "Stairs")
    out = cli("diff", a, b, "--no-rotate")
    assert out["layout"] == "Model"
    assert out["layout_selection_reason"] == "measure_defaults_to_model_space"
    assert out["active_layout_per_tilemode"] == "Layout1"
    assert [c["detail"] for c in out["changes"]] == ["layer: 'Deck' -> 'Stairs'"]
    # The explicit sheet is still what is compared: its border did not change.
    sheet = cli("diff", a, b, "--no-rotate", "--layout", "Layout1")
    assert sheet["layout"] == "Layout1" and sheet["layout_selection_reason"] == "explicit_arg"
    assert sheet["total_changes"] == 0


def test_default_diff_reports_erasing_every_model_entity(tmp_path):
    drawn = sheet_drawing(tmp_path / "drawn.dxf", "Deck")
    erased = sheet_drawing(tmp_path / "erased.dxf", None)
    out = cli("diff", drawn, erased, "--no-rotate")
    assert out["layout"] == "Model"
    assert (out["removed"], out["added"], out["total_changes"]) == (1, 0, 1)
    back = cli("diff", erased, drawn, "--no-rotate")
    assert (back["removed"], back["added"], back["total_changes"]) == (0, 1, 1)


def test_default_diff_of_two_sheet_only_drawings_compares_the_sheet(tmp_path):
    a = sheet_drawing(tmp_path / "a.dxf", None, "FRAME")
    b = sheet_drawing(tmp_path / "b.dxf", None, "TITLE")
    out = cli("diff", a, b, "--no-rotate")
    assert out["layout"] == "Layout1"
    assert out["layout_selection_reason"] == "measure_fallback_empty_model"
    assert out["modified"] == 1


@pytest.mark.skipif(not PUBLIC.is_file(), reason="public sample not present")
def test_default_diff_of_the_public_sheet_sample_sees_model_edits(tmp_path):
    shutil.copy(PUBLIC, tmp_path / "src.dwg")
    (tmp_path / "edit.js").write_text("""
const doc = cad.open("src.dwg", { layout: "Model" });
const tx = doc.beginEdit();
tx.set("3470", { layer: "Stairs" });
tx.set("3578", { text: "B/R WOOD FLOOR" });
const r = tx.commit("b.dwg", { strict: false });
if (!r.ok) throw new Error("commit failed");
return { ok: true };
""")
    cli("eval", "edit.js", cwd=tmp_path)
    out = cli("diff", "src.dwg", "b.dwg", cwd=tmp_path)
    assert out["layout"] == "Model"
    assert out["active_layout_per_tilemode"] == "ISO A1"
    assert out["modified"] == 2 and out["total_changes"] == 2
    assert {c["handle"] for c in out["changes"]} == {"3470", "3578"}
