"""End-to-end project consistency checks on a synthetic multi-sheet drawing set.

The drawings are generated at test time into ``tmp_path`` by
``scripts/make_synthetic_project_set.py``; no generated drawing is tracked. The
generator returns the expected result derived from its own construction, so the
construction is the ground truth: on the ``positive`` set the reported findings and
dangling references must equal it exactly (precision and recall 1.0), and on the
``clean`` set nothing may be reported.
"""

from __future__ import annotations

import hashlib
import importlib.util
import json
import os
import subprocess
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
GENERATOR = ROOT / "scripts" / "make_synthetic_project_set.py"

# Liveness bound only: a debug build audits the five small sheets in seconds.
AUDIT_TIMEOUT_S = 120.0

DISTRACTORS = ("101", "102", "1/100", "A-10", "B1")


@pytest.fixture(autouse=True)
def _context_discovery_boundary(tmp_path: Path) -> None:
    # Stop the CLI's upward .maiyulao-context.toml discovery at tmp_path.
    (tmp_path / ".git").mkdir()


def _load_generator():
    spec = importlib.util.spec_from_file_location("make_synthetic_project_set", GENERATOR)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def _cad_bin() -> str:
    binary = os.environ.get("CAD_BIN", "").strip()
    assert binary and Path(binary).is_file(), (
        f"CAD_BIN must point to a built maiyulao-cad binary, got {binary!r}"
    )
    return binary


def _hermetic_env() -> dict[str, str]:
    return {
        k: v
        for k, v in os.environ.items()
        if not k.startswith("CADPEEK_") and not k.startswith("MAIYULAO_")
    }


def _audit_raw(set_dir: Path, *args: str) -> str:
    proc = subprocess.run(
        [_cad_bin(), "audit", str(set_dir), "--json", *args],
        capture_output=True,
        text=True,
        env=_hermetic_env(),
        timeout=AUDIT_TIMEOUT_S,
    )
    assert proc.returncode == 0, f"audit failed ({proc.returncode}): {proc.stderr[-2000:]}"
    return proc.stdout


def _audit(set_dir: Path, *args: str) -> dict:
    return json.loads(_audit_raw(set_dir, *args))


def _build(out_dir: Path, variant: str) -> dict:
    return _load_generator().build_project_set(out_dir, variant)


def _finding_subject(finding: dict) -> str:
    detail = finding["detail"]
    return detail.get("drawing_no") or detail.get("field")


def test_positive_set_matches_ground_truth(tmp_path: Path) -> None:
    set_dir = tmp_path / "positive"
    gt = _build(set_dir, "positive")
    res = _audit(set_dir)
    assert res["ok"] is True
    pc = res["project_consistency"]
    assert pc is not None, res.get("project_consistency_unavailable_reason")

    findings = {(f["code"], _finding_subject(f)) for f in pc["findings"]}
    assert len(findings) == len(pc["findings"])
    assert findings == {tuple(f) for f in gt["findings"]}
    assert findings == {
        ("index_listed_not_provided", "A-104"),
        ("provided_not_indexed", "A-201"),
        ("index_title_mismatch", "A-102"),
        ("titleblock_field_values_differ", "project"),
    }

    dangling = {(r["token"], r["evidence_level"], r["class"]) for r in pc["dangling_refs"]}
    assert len(dangling) == len(pc["dangling_refs"])
    assert dangling == {tuple(r) for r in gt["dangling_refs"]}
    assert dangling == {
        ("A-301", "E3", "dangling_not_indexed"),
        ("A-104", "E3", "dangling_indexed_not_provided"),
        ("A-309", "E2", "dangling_not_indexed"),
    }
    assert pc["coverage"]["index_found"] is True

    # Every title block was extracted authoritatively: each drawing number appears once.
    sheet_nos = [s["drawing_no"] for s in pc["sheets"]]
    for drawing_no in gt["explicit_drawing_nos"]:
        assert sheet_nos.count(drawing_no) == 1, (drawing_no, sheet_nos)

    reported = [_finding_subject(f) for f in pc["findings"]]
    reported += [r["token"] for r in pc["dangling_refs"]]
    reported += [r["raw_text"] for r in pc["dangling_refs"]]
    for distractor in DISTRACTORS:
        assert distractor not in reported, (distractor, reported)

    pg_dangling_targets = {
        d["target_drawing_no"] for d in res["project_graph"]["dangling_callout_refs"]
    }
    assert "A-102" not in pg_dangling_targets
    assert {"A-104", "A-301"}.issubset(pg_dangling_targets)


def test_clean_set_has_no_findings(tmp_path: Path) -> None:
    set_dir = tmp_path / "clean"
    gt = _build(set_dir, "clean")
    assert gt["findings"] == [] and gt["dangling_refs"] == []
    res = _audit(set_dir)
    assert res["ok"] is True
    assert res["dangling_callouts_count"] == 0
    assert res["project_graph"]["dangling_callout_refs"] == []
    pc = res["project_consistency"]
    assert pc is not None, res.get("project_consistency_unavailable_reason")
    assert pc["findings"] == []
    assert pc["dangling_refs"] == []
    assert pc["coverage"]["index_found"] is True



@pytest.mark.parametrize("cap", [3, 4])
@pytest.mark.parametrize("variant", ["clean", "positive"])
def test_member_cap_makes_project_absence_unknown(tmp_path: Path, cap: int, variant: str) -> None:
    set_dir = tmp_path / variant
    _build(set_dir, variant)
    full = _audit(set_dir)["project_consistency"]
    assert _audit(set_dir, "--max-files", "5")["project_consistency"] == full
    result = _audit(set_dir, "--max-files", str(cap))
    assert result["members_total"] == 5
    assert result["members_checked"] == cap
    assert f"max_files_truncated(limit={cap},total=5)" in result["degraded_reasons"]

    pc = result["project_consistency"]
    assert pc["coverage"]["index_found"] is True
    assert pc["coverage"]["sheets_total"] == cap
    assert pc["coverage"]["references_total"] == full["coverage"]["references_total"]
    assert pc["dangling_refs"] == []
    assert {(item["check"], item["reason"]) for item in pc["not_evaluated"]} == {
        ("catalog_membership", "member_scan_truncated"),
        ("dangling_references", "member_scan_truncated"),
    }
    expected = set()
    if variant == "positive":
        expected.add(("index_title_mismatch", "A-102"))
        if cap == 4:
            expected.add(("titleblock_field_values_differ", "project"))
    assert {(f["code"], _finding_subject(f)) for f in pc["findings"]} == expected

def _digests(set_dir: Path) -> dict[str, str]:
    return {
        p.relative_to(set_dir).as_posix(): hashlib.sha256(p.read_bytes()).hexdigest()
        for p in sorted(set_dir.rglob("*"))
        if p.is_file()
    }


def test_generator_is_byte_deterministic(tmp_path: Path) -> None:
    for variant in ("positive", "clean"):
        first = tmp_path / f"{variant}_a"
        second = tmp_path / f"{variant}_b"
        _build(first, variant)
        _build(second, variant)
        digests = _digests(first)
        assert digests and all(name.endswith(".dxf") for name in digests)
        assert digests == _digests(second)


def test_audit_output_is_byte_identical_across_runs(tmp_path: Path) -> None:
    set_dir = tmp_path / "positive"
    _build(set_dir, "positive")
    assert _audit_raw(set_dir) == _audit_raw(set_dir)
