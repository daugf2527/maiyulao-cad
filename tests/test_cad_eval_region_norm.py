"""cad_eval's query/measure/audit honour `norm` the way the CLI's `--norm` does (#1408).

Before the fix these script calls read only `bbox`: a `norm` region was neither applied nor
refused, so a partial take-off silently came back as the whole drawing's totals.
"""

import json
import os
from pathlib import Path
import shutil
import subprocess

import pytest

FIXTURES = Path(__file__).resolve().parent / "fixtures" / "public_dwgs"
SHEET = "title_block-iso.dwg"
MULTI = "architectural_example-imperial.dwg"
QUARTER = [0.0, 0.0, 0.5, 0.5]
QUARTER_CLI = "0,0,0.5,0.5"
TOTALS = ("total_visible_entities", "total_inserts", "total_linear_length", "total_net_area")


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


@pytest.fixture(scope="module")
def ws(tmp_path_factory):
    root = tmp_path_factory.mktemp("norm_ws")
    for name in (SHEET, MULTI):
        src = FIXTURES / name
        if not src.is_file():
            pytest.skip(f"missing fixture {name}")
        shutil.copy(src, root / name)
    return root


def _cli(ws, *args):
    out = subprocess.run(
        [_binary(), *args, "--json"], capture_output=True, text=True, timeout=120, cwd=ws
    )
    payload = json.loads(out.stdout)
    assert out.returncode == 0 and payload.get("ok") is not False, payload
    return payload


def _eval_raw(ws, code):
    out = subprocess.run(
        [_binary(), "eval", "--workspace", str(ws), "--code", code, "--json"],
        capture_output=True, text=True, timeout=120,
    )
    return json.loads(out.stdout)


def _eval(ws, code):
    payload = _eval_raw(ws, code)
    assert payload.get("ok", True) is not False, payload
    return payload["result"]


def _call(fn, drawing, opts):
    return f"return cad.{fn}({json.dumps(drawing)}, {json.dumps(opts)})"


def _totals(body):
    return {k: body.get(k) for k in TOTALS}


def test_measure_norm_matches_cli_and_is_not_the_whole_drawing(ws):
    whole = _eval(ws, _call("measure", SHEET, {}))
    scripted = _eval(ws, _call("measure", SHEET, {"norm": QUARTER}))
    cli = _cli(ws, "measure", SHEET, "--norm", QUARTER_CLI)
    assert _totals(scripted) == _totals(cli)
    assert scripted["total_linear_length"] < whole["total_linear_length"]
    # The string form scripts may also pass is the same region.
    as_text = _eval(ws, _call("measure", SHEET, {"norm": QUARTER_CLI}))
    assert _totals(as_text) == _totals(cli)


def test_measure_loops_norm_matches_cli(ws):
    scripted = _eval(ws, _call("measure", SHEET, {"norm": QUARTER, "loops": True}))
    cli = _cli(ws, "measure", SHEET, "--loops", "--norm", QUARTER_CLI)
    whole = _cli(ws, "measure", SHEET, "--loops")
    key = "total_closed_loops" if "total_closed_loops" in cli else "total"
    assert scripted[key] == cli[key] != whole[key]


def test_measure_all_layouts_projects_norm_per_layout(ws):
    scripted = _eval(ws, _call("measure", MULTI, {"layout": "all", "norm": QUARTER}))
    cli = _cli(ws, "measure", MULTI, "--layout", "all", "--norm", QUARTER_CLI)
    whole = _eval(ws, _call("measure", MULTI, {"layout": "all"}))

    def per_layout(body):
        return {d["active_layout"]: _totals(d) for d in body["layouts_data"]}

    assert per_layout(scripted) == per_layout(cli)
    assert per_layout(scripted) != per_layout(whole)


def test_measure_rooms_accepts_norm_like_cli(ws):
    scripted = _eval(ws, _call("measure", SHEET, {"rooms": True, "norm": QUARTER}))
    cli = _cli(ws, "measure", SHEET, "--rooms", "--norm", QUARTER_CLI)
    assert scripted["rooms_count"] == cli["rooms_count"]
    assert scripted["active_layout"] == cli["active_layout"]


def test_query_norm_matches_cli(ws):
    whole = _eval(ws, _call("query", SHEET, {"count_only": True}))
    counted = _eval(ws, _call("query", SHEET, {"count_only": True, "norm": QUARTER}))
    cli_count = _cli(ws, "query", SHEET, "--count-only", "--norm", QUARTER_CLI)
    assert counted["total"] == cli_count["total"] < whole["total"]

    page = _eval(ws, _call("query", SHEET, {"norm": QUARTER}))
    cli_page = _cli(ws, "query", SHEET, "--norm", QUARTER_CLI)
    assert page["total"] == cli_page["total"]

    def handles(body):
        return sorted(e["handle"] for e in body["entities"])

    assert handles(page) == handles(cli_page)


def test_query_all_layouts_projects_norm_per_layout(ws):
    scripted = _eval(ws, _call("query", MULTI, {"layout": "all", "norm": QUARTER}))
    cli = _cli(ws, "query", MULTI, "--layout", "all", "--norm", QUARTER_CLI)
    whole = _eval(ws, _call("query", MULTI, {"layout": "all"}))
    assert scripted["total"] == cli["total"] < whole["total"]


def test_audit_norm_matches_cli(ws):
    scripted = _eval(ws, _call("audit", SHEET, {"norm": QUARTER}))["audit"]
    whole = _eval(ws, _call("audit", SHEET, {}))["audit"]
    cli = _cli(ws, "audit", SHEET, "--norm", QUARTER_CLI)
    keys = ("active_layout", "total_dims", "closed_loops_count", "open_segments_processed",
            "total_net_area_cad")
    assert {k: scripted.get(k) for k in keys} == {k: cli.get(k) for k in keys}
    assert {k: scripted.get(k) for k in keys} != {k: whole.get(k) for k in keys}


@pytest.mark.parametrize("layout", ["all", "ALL"])
@pytest.mark.parametrize("norm", [QUARTER, QUARTER_CLI])
def test_audit_all_layouts_refuses_partial_norm(ws, layout, norm):
    """One region cannot be projected from every layout at once. The CLI audits each layout
    with its own projection; a script audit says so instead of using the combined extent."""
    payload = _eval_raw(ws, _call("audit", MULTI, {"layout": layout, "norm": norm}))
    assert payload.get("ok") is False, payload
    assert payload.get("result") is None, payload
    message = payload.get("message", "")
    assert "norm" in message and "single layout" in message, payload


@pytest.mark.parametrize("fn", ["measure", "query", "audit"])
def test_whole_sheet_norm_is_no_filter(ws, fn):
    opts = {"count_only": True} if fn == "query" else {}
    whole = _eval(ws, _call(fn, SHEET, opts))
    full = _eval(ws, _call(fn, SHEET, {**opts, "norm": [0, 0, 1, 1]}))
    assert full == whole


@pytest.mark.parametrize("fn", ["measure", "query", "audit"])
def test_explicit_bbox_wins_over_norm_like_cli(ws, fn):
    opts = {"count_only": True} if fn == "query" else {}
    bbox = [0, 0, 50, 50]
    with_bbox = _eval(ws, _call(fn, SHEET, {**opts, "bbox": bbox}))
    both = _eval(ws, _call(fn, SHEET, {**opts, "bbox": bbox, "norm": QUARTER}))
    assert both == with_bbox


@pytest.mark.parametrize("fn", ["measure", "query", "audit"])
@pytest.mark.parametrize(
    "norm",
    [[0, 0, 2, 0.5], [-0.1, 0, 0.5, 0.5], [0.5, 0.5, 0.5, 0.5], [0, 0, 1], "0,0,x,1", True],
    ids=["above_one", "below_zero", "empty", "three_numbers", "not_a_number", "not_a_box"],
)
def test_bad_norm_is_refused_not_ignored(ws, fn, norm):
    opts = {"count_only": True} if fn == "query" else {}
    payload = _eval_raw(ws, _call(fn, SHEET, {**opts, "norm": norm}))
    assert payload.get("ok") is False, payload
    assert payload.get("result") is None, payload


def test_bad_norm_is_refused_in_rooms_and_all_layouts(ws):
    for opts in ({"rooms": True}, {"layout": "all"}):
        payload = _eval_raw(ws, _call("measure", MULTI, {**opts, "norm": [0, 0, 2, 0.5]}))
        assert payload.get("ok") is False, (opts, payload)
    payload = _eval_raw(ws, _call("query", MULTI, {"layout": "all", "norm": [0, 0, 2, 0.5]}))
    assert payload.get("ok") is False, payload


def test_malformed_norm_error_names_norm(ws):
    payload = _eval_raw(ws, _call("measure", SHEET, {"norm": [0, 0, 1]}))
    assert payload.get("ok") is False
    assert "norm" in json.dumps(payload).lower()
