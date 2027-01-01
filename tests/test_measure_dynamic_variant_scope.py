"""#1423: dynamic-block BOM variants share the scope of the rows beside them.

`measure`'s `dynamic_bom_variants` must follow the same layout, layers, region and nesting
as `by_block` / the `--instances` rows; `query --instances` and `inspect` must not stop at
the Model top level.
"""

import json
import os
import subprocess
from collections import Counter
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parents[1]
ARCH = REPO / "tests/fixtures/public_dwgs/architectural_example-imperial.dwg"
ANNO = REPO / "tests/fixtures/annotations/architectural_-_annotation_scaling_and_multileaders.dwg"
SHEET = "SECTIONS AND DETAILS"


def cad_bin() -> str:
    env_bin = os.environ.get("MAIYULAO_CAD_BIN") or os.environ.get("CAD_BIN")
    if env_bin:
        return env_bin
    root = REPO / "rust/cadpeek_rs/target"
    return str(max(root.glob("*/maiyulao-cad"), key=lambda p: p.stat().st_mtime_ns))


def run(*args):
    proc = subprocess.run(
        [cad_bin(), *map(str, args), "--json"], capture_output=True, text=True, timeout=120
    )
    assert proc.returncode == 0, proc.stderr[:800]
    return json.loads(proc.stdout)


def variant_totals(res):
    totals = Counter()
    for v in res.get("dynamic_bom_variants") or []:
        totals[v["canonical_block_name"]] += v["count"]
    return dict(totals)


def dynamic_by_block(res):
    return {b["block"]: b["dynamic_count"] for b in res["by_block"] if b["dynamic_count"]}


@pytest.fixture(scope="module")
def window_bbox():
    if not ARCH.exists():
        pytest.skip("public fixture missing")
    page = run("query", ARCH, "--instances", "--block", "Window", "--limit", "1")
    return ",".join(repr(c) for c in page["instances"][0]["bbox"])


def test_full_model_variants_match_dynamic_block_counts():
    res = run("measure", ARCH)
    assert variant_totals(res) == dynamic_by_block(res) == {
        "Door - Imperial": 4,
        "Window - Imperial": 8,
    }


@pytest.mark.parametrize("only", [(), ("--only", "blocks")])
def test_bbox_scopes_variants_to_the_framed_window(window_bbox, only):
    res = run("measure", ARCH, "--bbox", window_bbox, *only)
    assert res["total_inserts"] == 1
    assert variant_totals(res) == dynamic_by_block(res) == {"Window - Imperial": 1}


@pytest.mark.parametrize("only", ["lengths", "layer-areas"])
def test_projections_without_block_counts_carry_no_block_enrichments(window_bbox, only):
    """Variants and the duplicate count describe counted placements; a projection that counts
    none (no `by_block` / `total_inserts`) must not carry them, framed or not."""
    for extra in ((), ("--bbox", window_bbox)):
        res = run("measure", ARCH, "--layout", "Model", "--only", only, *extra)
        assert res["only"] == only
        for key in ("by_block", "total_inserts", "dynamic_bom_variants",
                    "overlapping_block_duplicates_count"):
            assert key not in res, (only, extra, key)


def test_instances_page_and_variants_share_one_region(window_bbox):
    res = run("measure", ARCH, "--bbox", window_bbox, "--instances")
    assert res["total"] == 1
    assert variant_totals(res) == {"Window - Imperial": 1}


@pytest.mark.parametrize("layout", ["Model", "all"])
def test_unmatched_layer_reports_no_variants(layout):
    res = run("measure", ARCH, "--layout", layout, "--layer", "NO_SUCH_LAYER_XYZ")
    assert not res.get("dynamic_bom_variants")


def test_paper_layout_variants_count_its_own_dynamic_blocks():
    res = run("measure", ANNO, "--layout", SHEET)
    totals = variant_totals(res)
    assert totals.get("Drawing Title") == dynamic_by_block(res)["Drawing Title"] == 4
    counts = {b["block"]: b["count"] for b in res["by_block"]}
    assert all(counts.get(name, 0) >= n for name, n in totals.items()), (totals, counts)


def test_query_instances_dynamic_blocks_follow_the_paper_layout():
    page = run("query", ANNO, "--instances", "--layout", SHEET, "--limit", "0")
    listed = {row["handle_hex"] for row in page["instances"]}
    dynamic = page.get("dynamic_blocks") or []
    assert any(d["canonical_block_name"] == "Drawing Title" for d in dynamic)
    assert {d["insert_handle"] for d in dynamic} <= listed
    assert len({d["insert_handle"] for d in dynamic}) == len(dynamic)


def host_handles(rows):
    return {row["handle_hex"] for row in rows if row["source_document_id"] == 0}


def dynamic_handles(res):
    handles = [d["insert_handle"] for d in res.get("dynamic_blocks") or []]
    assert len(handles) == len(set(handles)), "each INSERT is described once"
    return set(handles)


@pytest.fixture(scope="module")
def sheet_instances():
    if not ANNO.exists():
        pytest.skip("annotation fixture missing")
    page = run("query", ANNO, "--instances", "--layout", SHEET, "--limit", "0")
    assert dynamic_handles(page), "the sheet places dynamic Drawing Title blocks"
    return page


def test_query_instances_dynamic_blocks_describe_each_page(sheet_instances):
    """`dynamic_blocks` describe exactly the rows of the page they ride on, so paging the
    listing pages them too and every dynamic INSERT is reached exactly once."""
    rows, everything = sheet_instances["instances"], dynamic_handles(sheet_instances)
    seen = set()
    for offset in range(0, len(rows), 2):
        page = run("query", ANNO, "--instances", "--layout", SHEET, "--offset", offset, "--limit", 2)
        assert [r["handle_hex"] for r in page["instances"]] == [
            r["handle_hex"] for r in rows[offset:offset + 2]]
        listed = dynamic_handles(page)
        assert listed <= host_handles(page["instances"]), (offset, listed)
        assert listed == everything & host_handles(page["instances"]), offset
        seen |= listed
    assert seen == everything


def test_query_instances_block_filter_lists_no_foreign_dynamic_blocks(sheet_instances):
    static = sorted({r["block_name"] for r in sheet_instances["instances"]
                     if r["handle_hex"] not in dynamic_handles(sheet_instances)})
    assert static, "the sheet also places static blocks"
    page = run("query", ANNO, "--instances", "--layout", SHEET, "--block", static[0], "--limit", 0)
    assert page["instances"] and all(r["block_name"] == static[0] for r in page["instances"])
    assert "dynamic_blocks" not in page


def test_query_all_layouts_dynamic_blocks_follow_the_merged_page(sheet_instances):
    full = run("query", ANNO, "--instances", "--layout", "all", "--limit", "0")
    assert dynamic_handles(sheet_instances) <= dynamic_handles(full)
    assert dynamic_handles(full) <= host_handles(full["instances"])
    page = run("query", ANNO, "--instances", "--layout", "all", "--limit", "2")
    assert dynamic_handles(page) <= host_handles(page["instances"])
    assert dynamic_handles(page) == dynamic_handles(full) & host_handles(page["instances"])


def test_pyo3_query_instances_dynamic_blocks_follow_the_page(sheet_instances):
    cadpeek = pytest.importorskip("cadpeek")
    dynamic = [r["handle_hex"] in dynamic_handles(sheet_instances)
               for r in sheet_instances["instances"]]
    for offset in (dynamic.index(True), dynamic.index(False)):
        page = cadpeek.query(ANNO, instances=True, layout=SHEET, offset=offset, limit=1)
        page = json.loads(page) if isinstance(page, str) else page
        assert dynamic_handles(page) == (
            dynamic_handles(sheet_instances) & host_handles(page["instances"]))


def test_inspect_dynamic_blocks_cover_paper_layouts():
    res = run("inspect", ANNO)["inspect"]
    summary = res.get("dynamic_blocks")
    assert summary, "paper-space dynamic blocks must be reported"
    names = {v["canonical_block_name"] for v in summary["variants"]}
    assert "Drawing Title" in names
    assert summary["count"] >= 4
