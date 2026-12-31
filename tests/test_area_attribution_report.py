import re

import pytest

pytest.importorskip("ezdxf")
pytest.importorskip("shapely")
import area_attribution_report as aa


def evidence(**overrides):
    """A divergent drawing whose diagnostic replay matches no attribution rule."""
    ev = dict(measured=100.5, reference=100.0, gross_measured=150.0, gross_reference=140.0,
              nonplot_reference=None, coverage_count=0, loops=3, rings=3, sagitta_spread=0.0)
    ev.update(overrides)
    return ev


def test_sub_to_primary_table_complete():
    assert set(aa.SUB_TO_PRIMARY) == {f"A{i}" for i in range(1, 10)}
    assert set(aa.SUB_TO_PRIMARY.values()) <= set(aa.PRIMARY) - {"F"}
    assert aa.HUMAN_ONLY <= set(aa.SUB_TO_PRIMARY)
    assert aa.PRIMARY == ("A", "B", "C", "D", "E", "F")


def test_classify_exactly_one_primary():
    cases = [
        (evidence(measured=100.0 * 1e6), "A2"),
        (evidence(measured=100.0 / 645.16), "A2"),
        (evidence(nonplot_reference=100.5), "A7"),
        (evidence(coverage_count=2), "A8"),
        (evidence(rings=4), "A4"),
        (evidence(gross_measured=140.0), "A5"),
        (evidence(sagitta_spread=3e-4), "A3"),
        (evidence(), None),
    ]
    for ev, sub in cases:
        result = aa.classify(ev)
        assert result["primary"] in aa.PRIMARY and len(result["primary"]) == 1
        assert result["sub"] == sub
        assert result["primary"] == (aa.SUB_TO_PRIMARY[sub] if sub else "F")
        assert set(result) == {"primary", "sub", "rule", "reason"}
        assert result["reason"]
    # Rule-based attribution never claims a sub-class that needs a human reading.
    assert not {aa.classify(ev)["sub"] for ev, _ in cases} & aa.HUMAN_ONLY


def test_rule_order():
    both = evidence(measured=100.0 * 100.0, coverage_count=5, rings=9)
    assert aa.classify(both)["sub"] == "A2"
    assert aa.classify(evidence(coverage_count=5, rings=9))["sub"] == "A8"
    assert aa.classify(evidence(nonplot_reference=100.5, coverage_count=5))["sub"] == "A7"


def test_human_label_overrides_and_validates():
    label = dict(primary="D", sub="A6", reason="block transform reviewed by hand")
    result = aa.classify(evidence(measured=1e8), label)
    assert result == dict(primary="D", sub="A6", rule="human_label",
                          reason="block transform reviewed by hand")
    with pytest.raises(ValueError):
        aa.classify(evidence(), dict(primary="B", sub="A6", reason="mismatched table entry"))
    with pytest.raises(ValueError):
        aa.classify(evidence(), dict(primary="A", sub="A10", reason="unknown sub-class"))
    with pytest.raises(ValueError):
        aa.classify(evidence(), dict(primary="A", sub="A1", reason=""))


def test_unmatched_is_F_with_reason():
    result = aa.classify(evidence())
    assert result["primary"] == "F" and result["sub"] is None and result["rule"] == "unmatched"
    assert result["reason"].startswith("no rule matched: ")
    analytic = aa.classify(dict(rel_err=0.5, note="analytic case without diagnostic replay"))
    assert analytic["primary"] == "F" and "analytic case without diagnostic replay" in analytic["reason"]


def _sample_report(labels=None):
    compared = [
        ("aaaaaaaaaaaa", "synthetic", evidence(coverage_count=1)),
        ("bbbbbbbbbbbb", "synthetic", evidence(measured=100.0)),
        ("analytic:circle_r25", "analytic",
         dict(rel_err=0.2, note="analytic case without diagnostic replay")),
        ("analytic:ellipse_40x15", "analytic",
         dict(rel_err=0.0, note="analytic case without diagnostic replay")),
    ]
    corpus = {"synthetic": {"files": 2, "analytic_cases": 2, "compared": 2}}
    meta = dict(binary_sha16="0" * 16, script_sha16="1" * 16)
    return aa.build_report(meta, corpus, compared, [dict(case_id="cccccccccccc", reason="x")],
                           labels or {})


def _keys(value):
    if isinstance(value, dict):
        for key, inner in value.items():
            yield key
            yield from _keys(inner)
    elif isinstance(value, list):
        for inner in value:
            yield from _keys(inner)


def test_report_has_no_rate_fields():
    report = _sample_report()
    banned = re.compile(r"accuracy|correct|pass_rate|precision|recall")
    assert not [k for k in _keys(report) if banned.search(k)]
    assert [c["case_id"] for c in report["cases"]] == ["analytic:circle_r25", "aaaaaaaaaaaa"]
    case = report["cases"][1]
    assert case["evidence_ref"] == ("python scripts/eval/area_attribution_report.py "
                                    "--corpus synthetic --case aaaaaaaaaaaa")
    assert report["cases"][0]["evidence_ref"].endswith("--corpus synthetic --case analytic:circle_r25")
    assert report["_meta"]["kind"] == "area-attribution-report"
    assert report["_meta"]["net_rel_limit"] == aa.NET_REL_LIMIT == 1e-4


def test_counts_include_all_keys():
    report = _sample_report()
    assert list(report["counts_by_primary"]) == list(aa.PRIMARY)
    assert set(report["counts_by_sub"]) == {f"A{i}" for i in range(1, 10)}
    assert report["counts_by_primary"] == dict(A=0, B=1, C=0, D=0, E=0, F=1)
    assert report["counts_by_sub"]["A8"] == 1 and sum(report["counts_by_sub"].values()) == 1
    labelled = _sample_report({"analytic:circle_r25": dict(primary="A", sub="A9",
                                                            reason="expected value typo")})
    assert labelled["counts_by_primary"]["A"] == 1 and labelled["counts_by_sub"]["A9"] == 1
    assert labelled["counts_by_primary"]["F"] == 0
