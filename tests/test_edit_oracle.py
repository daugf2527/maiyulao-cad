"""Checks for the independent ezdxf edit oracle (scripts/eval/edit_oracle.py).

The oracle reads the source and the published output with ezdxf, a reader that shares no
code with the editor, and applies a few semantic checks. test_all_dxf_samples_pass runs the
real CLI on the repository sample manifest; the other tests feed the check function two
ezdxf-built documents directly, so they need no CLI.
"""
from __future__ import annotations

import json
import os
from pathlib import Path, PurePosixPath
import subprocess
import sys

import ezdxf
import pytest
import yaml

import edit_oracle

ROOT = Path(__file__).resolve().parents[1]
MANIFEST = ROOT / "tests" / "fixtures" / "edit_oracle_samples.json"
NIGHTLY = ROOT / ".github" / "workflows" / "nightly.yml"
DWG_STEP = "Optional edit oracle on DWG samples (ODA→DXF→ezdxf)"
REQUIRED_IDS = {"door_attr", "apartment_text", "apartment_dim_override", "torture_text"}
CHECK_NAMES = ["target_value", "handle_set", "undeclared_unchanged", "audit_errors"]


def text_doc(target_text, other_text):
    """Two TEXT entities in Model; ezdxf assigns the same handles for the same build order."""
    doc = ezdxf.new()
    msp = doc.modelspace()
    target = msp.add_text(target_text, dxfattribs={"layer": "LABEL"})
    other = msp.add_text(other_text, dxfattribs={"layer": "LABEL"})
    return doc, target.dxf.handle, other.dxf.handle


def by_name(checks):
    assert [c["name"] for c in checks] == CHECK_NAMES
    return {c["name"]: c for c in checks}


def test_samples_manifest_is_relative_and_unique():
    data = json.loads(MANIFEST.read_text(encoding="utf-8"))
    assert data["version"] == 1
    samples = edit_oracle.load_samples(MANIFEST)
    ids = [s["id"] for s in samples]
    assert len(ids) == len(set(ids))
    assert set(ids) >= REQUIRED_IDS
    for sample in samples:
        (kind, rel), = sample["source"].items()
        assert kind in {"create", "fixture"}
        assert not PurePosixPath(rel).is_absolute() and ".." not in PurePosixPath(rel).parts
        assert (ROOT / rel).is_file(), rel
        assert sample["formats"] and set(sample["formats"]) <= {"dxf", "dwg"}
        assert {"select", "set", "expected_old", "expect"} <= set(sample)
    raw = MANIFEST.read_text(encoding="utf-8")
    for marker in ("/home/", "/Users/", "/tmp/", ":\\"):
        assert marker not in raw


def test_all_dxf_samples_pass(tmp_path):
    assert edit_oracle.main(["--out", str(tmp_path)]) == 0
    report = json.loads((tmp_path / "report.json").read_text(encoding="utf-8"))
    assert report["_meta"]["kind"] == "edit-oracle-report"
    assert report["_meta"]["basis"] == "independent_ezdxf"
    assert report["passed"] == report["total"] >= 4
    assert {r["sample"] for r in report["results"]} >= REQUIRED_IDS
    for result in report["results"]:
        assert result["ok"] is True
        assert result["basis"] == "independent_ezdxf"
        assert result["format"] == "dxf"
        assert [c["name"] for c in result["checks"]] == CHECK_NAMES
        assert all(c["ok"] for c in result["checks"])
        assert [c["name"] for c in result["invariants"]] == ["edit_published"]


def test_check_passes_when_only_target_changes():
    src, handle, _ = text_doc("OLD", "KEEP")
    out, out_handle, _ = text_doc("NEW", "KEEP")
    assert out_handle == handle
    checks = by_name(edit_oracle.check(src, out, handle, {"text": "NEW"}))
    assert all(c["ok"] for c in checks.values()), checks


def test_check_flags_undeclared_text_change():
    src, handle, other = text_doc("OLD", "KEEP")
    out, _, _ = text_doc("NEW", "CHANGED")
    checks = by_name(edit_oracle.check(src, out, handle, {"text": "NEW"}))
    assert checks["target_value"]["ok"] is True
    assert checks["undeclared_unchanged"]["ok"] is False
    assert other in json.dumps(checks["undeclared_unchanged"]["detail"])


def test_check_flags_wrong_target_value():
    src, handle, _ = text_doc("OLD", "KEEP")
    out, _, _ = text_doc("OLD", "KEEP")
    checks = by_name(edit_oracle.check(src, out, handle, {"text": "NEW"}))
    assert checks["target_value"]["ok"] is False
    assert checks["undeclared_unchanged"]["ok"] is True


def test_check_flags_added_entity():
    src, handle, _ = text_doc("OLD", "KEEP")
    out, _, _ = text_doc("NEW", "KEEP")
    extra = out.modelspace().add_line((0, 0), (1, 0))
    checks = by_name(edit_oracle.check(src, out, handle, {"text": "NEW"}))
    assert checks["handle_set"]["ok"] is False
    assert checks["handle_set"]["detail"]["added"] == [extra.dxf.handle]


def test_select_target_requires_exactly_one_match():
    doc, _, _ = text_doc("SAME", "SAME")
    with pytest.raises(ValueError):
        edit_oracle.select_target(doc, {"etype": "TEXT", "text": "SAME"})
    with pytest.raises(ValueError):
        edit_oracle.select_target(doc, {"etype": "TEXT", "text": "MISSING"})
    first = edit_oracle.select_target(doc, {"etype": "TEXT", "text": "SAME", "index": 0})
    second = edit_oracle.select_target(doc, {"etype": "TEXT", "text": "SAME", "index": 1})
    assert int(first, 16) < int(second, 16)


def test_dwg_mode_without_oda_exits_2(tmp_path):
    env = {k: v for k, v in os.environ.items() if not k.startswith(("CADPEEK_", "MAIYULAO_"))}
    env["ODA_BIN"] = str(tmp_path / "missing")
    # timeout is a liveness bound: the missing-converter exit happens before any CLI call.
    process = subprocess.run(
        [sys.executable, str(ROOT / "scripts" / "eval" / "edit_oracle.py"), "--dwg",
         "--out", str(tmp_path / "out")],
        capture_output=True, text=True, timeout=120, env=env, cwd=ROOT)
    assert process.returncode == 2, process.stderr
    assert "ODA File Converter not found" in process.stderr
    assert not (tmp_path / "out" / "report.json").exists()


def test_dwg_mode_records_failed_conversion_without_raising(tmp_path, monkeypatch):
    """A converter that cannot read the edited DWG fails the sample instead of passing it."""
    monkeypatch.syspath_prepend(str(ROOT / "scripts"))
    import oracle_eval

    cli = edit_oracle.common.cad_bin()
    sample = next(s for s in edit_oracle.load_samples(MANIFEST) if s["id"] == "door_attr")
    (_, rel), = sample["source"].items()
    calls = []

    def fake_oda_convert(dwgs, chunk=40, timeout=900):
        calls.append([Path(p).name for p in dwgs])
        result = {}
        for path in map(Path, dwgs):
            if path.name.endswith(".edited.dwg"):
                result[path] = None
            else:
                # Stand-in for the converter: the same create spec written as DXF keeps the
                # handles of the DWG source.
                twin = tmp_path / "twins" / f"{path.stem}.dxf"
                twin.parent.mkdir(exist_ok=True)
                twin.unlink(missing_ok=True)
                edit_oracle.run_cli(cli, ["annotate", "--create", ROOT / rel, "-o", twin, "--json"])
                result[path] = twin
        return result

    oda = tmp_path / "ODAFileConverter"
    oda.write_text("")
    monkeypatch.setenv("ODA_BIN", str(oda))
    monkeypatch.setattr(oracle_eval, "oda_convert", fake_oda_convert)
    out = tmp_path / "out"
    assert edit_oracle.main(["--dwg", "--only", "door_attr", "--out", str(out)]) == 1
    assert oracle_eval.ODA_BIN == oda
    assert calls == [["door_attr.dwg"], ["door_attr.dwg", "door_attr.edited.dwg"]]
    report = json.loads((out / "report.json").read_text(encoding="utf-8"))
    assert report["_meta"]["basis"] == "independent_ezdxf_via_oda"
    assert report["passed"] == 0 and report["total"] == 1
    result, = report["results"]
    assert result["format"] == "dwg"
    assert result["basis"] == "independent_ezdxf_via_oda"
    assert result["ok"] is False
    assert [c["name"] for c in result["checks"]] == ["oda_convert"]
    assert result["checks"][0]["ok"] is False
    assert [c["name"] for c in result["invariants"]] == ["edit_published"]
    assert result["invariants"][0]["ok"] is True


def test_dwg_mode_runs_only_dwg_samples(tmp_path, monkeypatch):
    monkeypatch.syspath_prepend(str(ROOT / "scripts"))
    import oracle_eval

    oda = tmp_path / "ODAFileConverter"
    oda.write_text("")
    monkeypatch.setenv("ODA_BIN", str(oda))
    monkeypatch.setattr(oracle_eval, "oda_convert", lambda dwgs, **_: {p: None for p in dwgs})
    out = tmp_path / "out"
    assert edit_oracle.main(["--dwg", "--out", str(out)]) == 1
    report = json.loads((out / "report.json").read_text(encoding="utf-8"))
    dwg_ids = {s["id"] for s in edit_oracle.load_samples(MANIFEST) if "dwg" in s["formats"]}
    assert dwg_ids == {"door_attr", "apartment_text", "apartment_dim_override"}
    assert {r["sample"] for r in report["results"]} == dwg_ids
    for result in report["results"]:
        assert result["ok"] is False
        assert [(c["name"], c["ok"]) for c in result["checks"]] == [("oda_convert", False)]


def test_nightly_runs_gated_dwg_edit_oracle():
    workflow = yaml.safe_load(NIGHTLY.read_text(encoding="utf-8"))
    steps = workflow["jobs"]["l4-public-oracle"]["steps"]
    names = [step.get("name", "") for step in steps]
    oda_index = next(i for i, name in enumerate(names) if name.startswith("Optional L4 ODA oracle"))
    assert names.count(DWG_STEP) == 1
    index = names.index(DWG_STEP)
    assert index > oda_index
    step = steps[index]
    assert step["env"]["ODA_APPIMAGE_URL"] == "${{ secrets.ODA_APPIMAGE_URL }}"
    for marker in ("ODA_APPIMAGE_URL", "exit 0", "edit_oracle.py --dwg"):
        assert marker in step["run"]
    retain = steps[index + 1]
    assert retain["if"] == "failure()"
    assert retain["uses"].startswith("actions/upload-artifact@")
