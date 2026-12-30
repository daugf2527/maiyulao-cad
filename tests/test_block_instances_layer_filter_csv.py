"""Issue #1126: ``block_instances(layer_filter=...)`` must split commas like CLI ``--layer``."""
import pytest

from test_spline_conservation import cli

ezdxf = pytest.importorskip("ezdxf")
cadpeek = pytest.importorskip("cadpeek")

LAYERS = {"A-DOOR": 3, "B-DOOR": 2, "门窗": 1}


@pytest.fixture(scope="module")
def doors(tmp_path_factory):
    path = str(tmp_path_factory.mktemp("bi1126") / "doors.dxf")
    doc = ezdxf.new("R2018")
    doc.blocks.new("DOOR").add_line((0, 0), (1, 0))
    msp = doc.modelspace()
    for i, (layer, n) in enumerate(LAYERS.items()):
        doc.layers.add(layer)
        for k in range(n):
            # Tiny and huge coordinates must not change layer membership.
            for x in (i * 1e-9 + k * 1e-10, i * 1e9 + k * 1e8):
                msp.add_blockref("DOOR", (x, 0), dxfattribs={"layer": layer})
    doc.saveas(path)
    return path


def _bi(path, layer_filter, **kw):
    kw.setdefault("limit", 0)
    return cadpeek.block_instances(path, layout="Model", auto_rotate=False,
                                   layer_filter=layer_filter, **kw)


@pytest.mark.parametrize("layer_filter, expected", [
    ("A-DOOR", 6),
    ("B-DOOR", 4),
    ("A-DOOR,B-DOOR", 10),
    (" a-door , ,B-DOOR ,", 10),
    ("A-DOOR,B-DOOR,门窗", 12),
    ("A-DOOR,A-DOOR", 6),
    ("A-DOOR,NO_SUCH_LAYER", 6),
    ("NO_SUCH_LAYER", 0),
    (",", 12),
    ("", 12),
    (None, 12),
])
def test_block_instances_layer_filter_csv_union(doors, layer_filter, expected):
    res = _bi(doors, layer_filter)
    assert res["total"] == expected
    assert len(res["instances"]) == expected
    assert not res["degraded"]
    got = {r["layer"].lower() for r in res["instances"]}
    wanted = {t.strip().lower() for t in (layer_filter or "").split(",") if t.strip()}
    if wanted:
        assert got <= wanted
    else:
        # All-blank CSV ("," / "" / None) means *no* filter: every layer is returned.
        assert got == {name.lower() for name in LAYERS}


def test_block_instances_layer_filter_matches_cli_and_query_entities(doors):
    csv = "A-DOOR,B-DOOR"
    per_layer = sum(_bi(doors, name)["total"] for name in csv.split(","))
    sdk = _bi(doors, csv)
    cli_res = cli("query", doors, "--instances", "--layer", csv, "--limit", "0")
    qe = cadpeek.query_entities(doors, layout="Model", auto_rotate=False, types=["INSERT"],
                                layers=csv.split(","), limit=0)
    assert sdk["total"] == per_layer == cli_res["total"] == qe["total"] == 10
    key = lambda r: (r["layer"].lower(), r["x"], r["y"])  # noqa: E731
    assert sorted(map(key, sdk["instances"])) == sorted(map(key, cli_res["instances"]))
    # Paging over the CSV union keeps the same total and stops at its end.
    page = _bi(doors, csv, offset=9, limit=5)
    assert (page["total"], page["returned"], page["next_offset"]) == (10, 1, None)
