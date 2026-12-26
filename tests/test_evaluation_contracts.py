"""Negative controls for the verification harness, independent of the CAD core."""
import copy
import json
from pathlib import Path
import sys

import pytest

import common
import libprobes
import probes


@pytest.mark.parametrize("value", [None, False, -1, "0", float("nan"), float("inf")])
def test_quantity_requires_real_evidence(value):
    with pytest.raises(ValueError):
        common.quantity({"net": value}, "net")
    assert common.quantity({"net": 0}, "net") == 0


def test_one_candidate(monkeypatch, tmp_path):
    first = tmp_path / "cli"
    for key in common.CLI_KEYS:
        monkeypatch.setenv(key, str(first))
    assert common.cad_bin() == str(first)
    monkeypatch.setenv("CAD_BIN", str(tmp_path / "other"))
    with pytest.raises(ValueError):
        common.cad_bin()


def test_crafted_checks_the_actual_flat_schema(monkeypatch):
    monkeypatch.setattr(libprobes, "CASES", {"tiny": ""})
    good = {"case": "tiny", **{verb: {"rc": 0, "json": True, "sec": 1, "rss": 12}
                              for verb in libprobes.CRAFTED_VERBS}}
    assert libprobes.validate_crafted([good]) == 0
    for change in ({"rc": 1}, {"rc": -11}, {"rc": "TIMEOUT"}, {"sec": 11}, {"rss": 1025}, {"json": False}):
        bad = copy.deepcopy(good)
        bad["measure"].update(change)
        with pytest.raises(AssertionError):
            libprobes.validate_crafted([bad])
    for rows in ([], [good, good], [{"case": "tiny", "res": good}]):
        with pytest.raises(AssertionError):
            libprobes.validate_crafted(rows)


def test_projection_snapshot_requires_attribution():
    from update_public_snapshot import _solid_delta

    before = (50, {"a": 20, "b": 10})
    assert _solid_delta(before, (40, {"a": 10, "b": 10}))["changed_instances"] == 1
    with pytest.raises(ValueError, match="instance set"):
        _solid_delta(before, (40, {"a": 20}))
    with pytest.raises(ValueError, match="outside solid"):
        _solid_delta(before, (41, {"a": 10, "b": 10}))
    with pytest.raises(ValueError, match="no measurable"):
        _solid_delta(before, before)


def test_geometry_rejects_empty_check_map():
    from geomprobes import validate_geometry
    cases = [{"case": str(i), "offset": [0, 0], "expected_net": 1, "ok": {}} for i in range(21)]
    cases.extend({"case": "pdf_clamp_long_line", "far": n} for n in (150, 1000, 10000, 100000, 10000000))
    cases.append({"case": "pdf_zero_length_and_points"})
    with pytest.raises(AssertionError, match="area mismatch"):
        validate_geometry(cases)


def test_query_rejects_stuck_or_changed_cursor(monkeypatch):
    page = dict(total=2, offset=0, returned=1, truncated=True,
                next_offset=1, entities=[{}], snapshot_version="a")
    for change in ({"next_offset": 0}, {"truncated": False}, {"returned": 2}):
        monkeypatch.setattr(probes, "cad", lambda *args, change=change: {**page, **change})
        with pytest.raises(ValueError):
            probes.q_all("dummy")
    pages = iter([page, dict(page, offset=1, snapshot_version="b", truncated=False, next_offset=None)])
    monkeypatch.setattr(probes, "cad", lambda *args: next(pages))
    with pytest.raises(ValueError):
        probes.q_all("dummy")


def test_failed_row_never_counts_as_lossless():
    assert not probes.passed("paginate", {"error": "failed"})
    assert not probes.passed("paginate", {"same_sequence": True, "same_multiset": True})
    assert not probes.passed("determinism", {"inspect": "identical"})


def test_l3_cannot_award_two_missing_quantities(monkeypatch):
    import l3_agent_qa_eval as qa
    monkeypatch.setattr(qa, "_run_cli", lambda *args: {})
    with pytest.raises(ValueError):
        qa._eval_one("dummy", dict(file="x", cmd=["conserve_area"], op="eq", expected=0), {})


def test_snapshot_check_is_read_only(monkeypatch, tmp_path):
    pytest.importorskip("shapely")
    import update_public_snapshot as snapshot
    fixtures = [tmp_path / f"{i}.dwg" for i in range(15)]
    for path in fixtures:
        path.touch()
    old = {"count": 15, "files": [{"file": p.name, "visible_entities": 2} for p in fixtures]}
    manifest = tmp_path / "snapshot.json"
    before = json.dumps(old)
    manifest.write_text(before)
    monkeypatch.setattr(snapshot, "PUBLIC_DIR", tmp_path)
    monkeypatch.setattr(snapshot, "SNAPSHOT_PATH", manifest)
    meta = dict(measure_active_layout="Model", layout_selection_reason="", active_layout_per_tilemode="",
                units="mm", units_source="", excluded_nonplot_layers=[])
    monkeypatch.setattr(snapshot, "collect_entry", lambda b, p: (dict(file=p.name, visible_entities=3), meta))
    monkeypatch.setattr(sys, "argv", ["snapshot", "--check"])
    assert snapshot.main() == 1
    assert manifest.read_text() == before
    fixtures[0].unlink()
    with pytest.raises(ValueError):
        snapshot.main()
