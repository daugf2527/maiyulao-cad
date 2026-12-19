"""The public Python query wrapper can include the page's native block definitions."""

import cadpeek
import pytest


@pytest.mark.parametrize("ext", ["dxf", "dwg"])
def test_query_entities_include_blocks(tmp_path, ext):
    path = tmp_path / f"blocks.{ext}"
    drawing = {
        "units": "mm",
        "blocks": [
            {
                "name": "CHILD",
                "base_point": [1, 2],
                "entities": [{"type": "line", "from": [1, 2], "to": [4, 6]}],
            },
            {
                "name": "PARENT",
                "entities": [{"type": "insert", "block": "CHILD", "at": [10, 10]}],
            },
            {
                "name": "OTHER",
                "entities": [{"type": "circle", "center": [0, 0], "radius": 2}],
            },
        ],
        "entities": [
            {"type": "insert", "block": "PARENT", "at": [100, 0]},
            {"type": "insert", "block": "OTHER", "at": [200, 0]},
        ],
    }
    assert cadpeek.create_drawing(drawing, path)["readback_verified"]

    opts = {"layout": "Model", "types": ["INSERT"], "block_name": "PARENT", "limit": 1}
    baseline = cadpeek.query_entities(path, **opts)
    result = cadpeek.query_entities(path, include_blocks=True, **opts)
    assert [row["block_name"] for row in result["instances"]] == ["PARENT"]
    child, parent = result.pop("blocks")
    assert [child["name"], parent["name"]] == ["CHILD", "PARENT"]
    assert child["base_point"] == [1, 2]
    assert child["entities"][0]["to"] == [4, 6]
    assert parent["entities"][0]["block"] == "CHILD"
    assert result == baseline == cadpeek.query_entities(path, include_blocks=False, **opts)

    with pytest.raises(ValueError, match="include_blocks requires INSERT instance mode"):
        cadpeek.query_entities(path, layout="Model", types=["LINE"], include_blocks=True)
    with pytest.raises(ValueError, match="include_blocks requires INSERT instance mode"):
        cadpeek.query_entities(path, include_blocks=True, count_only=True, **opts)
