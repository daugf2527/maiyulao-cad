"""Edit fidelity spike harness: refusal classification and summary counting (pure functions only;
the full public-corpus run is a manual step, see docs/drawing-edit-plan.md)."""
import edit_fidelity_spike as spike


def _probe(status, detail=""):
    return {"status": status, "detail": detail}


LEGACY = "error [LOSSY_WRITE_REFUSED]: LOSSY_WRITE_REFUSED: entity_attributes(2: first=0x796)"
XDICT = "error [INVALID_ARGS]: InvalidArgs: operations[0]: protected extension dictionary 0x75E"
DYNAMIC = ("error [INVALID_ARGS]: InvalidArgs: operations[0]: expected a static XY INSERT "
           "with exact block name and no attributes or array")
XREF = "error [INVALID_ARGS]: InvalidArgs: edits of drawings with external references are unsupported"


def test_classify_refusal_maps_known_messages():
    assert spike.classify_refusal(LEGACY) == "legacy_multiline_attrib"
    assert spike.classify_refusal(XDICT) == "protected_xdict"
    assert spike.classify_refusal(DYNAMIC) == "dynamic_or_anonymous_block"
    assert spike.classify_refusal(XREF) == "xref_unsupported"
    assert spike.classify_refusal("LOSSY_WRITE_REFUSED: object_content(1: first=0xC)") == "lossy_other"
    assert spike.classify_refusal("error [IO]: disk full") == "other"
    assert spike.classify_refusal("") == "other"


def test_classify_refusal_xref_wins_over_lossy_attributes():
    both = XREF + "; " + LEGACY
    assert spike.classify_refusal(both) == "xref_unsupported"


def test_summarize_counts_candidates_only():
    rows = [
        {"file": "a.dwg", "whole_doc_writeback": _probe("OK"),
         "set_attribute": _probe("NO_CANDIDATE"), "set_text_value": _probe("OK")},
        {"file": "b.dwg", "whole_doc_writeback": _probe("REFUSED", LEGACY),
         "set_attribute": _probe("REFUSED", LEGACY), "set_text_value": _probe("NO_CANDIDATE")},
        {"file": "c.dwg", "whole_doc_writeback": _probe("OK"),
         "set_attribute": _probe("READBACK_MISMATCH"), "set_text_value": _probe("NO_CANDIDATE")},
    ]
    s = spike.summarize(rows)
    assert s["whole_doc_writeback"] == {"ok": 2, "total": 3}
    assert s["set_attribute"] == {"ok": 0, "candidates": 2}
    assert s["set_text_value"] == {"ok": 1, "candidates": 1}


def test_summarize_refusal_classes():
    rows = [
        {"file": "a.dwg", "whole_doc_writeback": _probe("REFUSED", XREF),
         "set_attribute": _probe("NO_CANDIDATE"), "set_text_value": _probe("NO_CANDIDATE")},
        {"file": "b.dwg", "whole_doc_writeback": _probe("REFUSED", LEGACY),
         "set_attribute": _probe("REFUSED", LEGACY), "set_text_value": _probe("REFUSED", XDICT)},
        {"file": "c.dwg", "whole_doc_writeback": _probe("REFUSED", LEGACY),
         "set_attribute": _probe("REFUSED", DYNAMIC), "set_text_value": _probe("OK")},
    ]
    classes = spike.summarize(rows)["refusal_classes"]
    assert classes == {
        "whole_doc_writeback": {"xref_unsupported": 1, "legacy_multiline_attrib": 2},
        "set_attribute": {"legacy_multiline_attrib": 1, "dynamic_or_anonymous_block": 1},
        "set_text_value": {"protected_xdict": 1},
    }


def test_summarize_empty_rows():
    s = spike.summarize([])
    assert s["whole_doc_writeback"] == {"ok": 0, "total": 0}
    assert s["set_attribute"] == {"ok": 0, "candidates": 0}
    assert s["refusal_classes"] == {"whole_doc_writeback": {}, "set_attribute": {},
                                    "set_text_value": {}}
