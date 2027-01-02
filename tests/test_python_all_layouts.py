"""Compare public Python selectors with the CLI on model and paper space (#1835)."""

import json
import os
from pathlib import Path
import shutil
import subprocess

import pytest

cadpeek = pytest.importorskip("cadpeek")


@pytest.fixture(scope="module")
def drawing(tmp_path_factory):
    source = Path(__file__).parent / "fixtures" / "public_dwgs" / "blocks_and_tables_-_metric.dwg"
    return shutil.copy(source, tmp_path_factory.mktemp("python_layouts") / "plan.dwg")


def cli(drawing, verb, *flags):
    result = subprocess.run(
        [os.environ["MAIYULAO_CAD_BIN"], verb, str(drawing), "--layout", "all", "--json", *flags],
        capture_output=True, text=True, check=True, timeout=120,
    )
    body = json.loads(result.stdout)
    return body["inspect"] if verb == "inspect" else body


@pytest.mark.parametrize("verb, options, flags, fields", [
    ("measure", {}, [], ("total_linear_length", "total_net_area", "total_visible_entities")),
    ("measure", {"loops": True, "limit": 2}, ["--loops", "--limit", "2"],
     ("total_net_area", "total", "returned", "truncated")),
    ("inspect", {}, [], ("visible_entities", "bbox")),
    ("audit", {}, [], ("total_dims", "dim_anomalies_total")),
])
def test_layout_summaries(drawing, verb, options, flags, fields):
    actual = getattr(cadpeek, verb)(drawing, layout="ALL", **options)
    expected = cli(drawing, verb, *flags)
    key = "layouts_inspected" if verb == "inspect" else "layouts_data"
    assert actual["ok"] and actual["multi_layout"]
    assert actual["doc_id"] == expected["doc_id"]
    assert actual["layout_count"] == 2
    assert [r["active_layout"] for r in actual[key]] == ["Model", "ISO A1"]
    for row, reference in zip(actual[key], expected[key], strict=True):
        assert row["active_layout"] == reference["active_layout"]
        for field in fields:
            assert row[field] == reference[field]
    if verb == "measure":
        assert actual["total_net_area"] is None


@pytest.mark.parametrize("options, flags, key", [
    ({"offset": 2, "limit": 3}, ["--offset", "2", "--limit", "3"], "entities"),
    ({"bbox": (-1, -1, 1, 1)}, ["--bbox=-1,-1,1,1"], "entities"),
    ({"instances": True, "limit": 1, "include_blocks": True},
     ["--instances", "--limit", "1", "--include-blocks"], "instances"),
])
def test_query_all_page(drawing, options, flags, key):
    actual = cadpeek.query(drawing, layout="all", **options)
    expected = cli(drawing, "query", *flags)
    assert actual["layout_count"] == 2
    assert actual[key] and actual[key] == expected[key]
    if options.get("include_blocks"):
        assert actual["blocks"] == expected["blocks"]
    for field in ("snapshot_version", "total", "offset", "returned", "next_offset"):
        assert actual[field] == expected[field]


def test_single_layout_and_incompatible_queries(drawing):
    assert cadpeek.inspect(drawing, layout="Model")["active_layout"] == "Model"
    for options in ({"count_only": True}, {"group_by": "layer"}):
        with pytest.raises(ValueError, match="counts require one layout"):
            cadpeek.query(drawing, layout="all", **options)
    with pytest.raises(ValueError, match="include_properties"):
        cadpeek.query(drawing, layout="all", include_properties=True)
