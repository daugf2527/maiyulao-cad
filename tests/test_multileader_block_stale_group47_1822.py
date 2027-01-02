"""AutoCAD's own block MULTILEADERs keep their content block (#1822).

AutoCAD leaves group 47's translation stale once the content moves, while group 15 holds
the current location. The stale matrix used to fail the block as
`unsupported_block_transform`: render silently dropped the _DetailCallout bubble and its
values, and query/inspect framed only the leader and the bare content anchor.
"""

import json
import os
import subprocess
from pathlib import Path

import pytest

REPO = Path(__file__).resolve().parents[1]
FIXTURE = REPO / "tests/fixtures/annotations/architectural_-_annotation_scaling_and_multileaders.dwg"
# Block MULTILEADERs whose group 47 X translation is stale by -0.315, +0.914 and +0.171.
STALE = {0x323C: "323C", 0x3249: "3249", 0x5D2D: "5D2D"}
# _DetailCallout draws a CIRCLE r=0.25 around its base point; 323C places it at scale 24.
BUBBLE_R = 0.25 * 24.0


def _binary():
    configured = os.environ.get("MAIYULAO_CAD_BIN")
    if configured:
        return str(Path(configured).resolve())
    target = REPO / "rust" / "cadpeek_rs" / "target"
    for profile in ("debug", "release"):
        name = "maiyulao-cad.exe" if os.name == "nt" else "maiyulao-cad"
        native = target / profile / name
        if native.is_file():
            return str(native)
    pytest.skip("Build the CLI or set MAIYULAO_CAD_BIN")


def _run(*args, env=None):
    out = subprocess.run(
        [_binary(), *map(str, args)], capture_output=True, text=True, timeout=120, env=env, check=False
    )
    assert out.returncode == 0, out.stderr
    return out.stdout


@pytest.fixture(scope="module")
def rows():
    if not FIXTURE.is_file():
        pytest.skip(f"fixture missing: {FIXTURE}")
    out = _run(
        "query", FIXTURE, "--type", "MULTILEADER", "--layout", "Model", "--include-points", "--json"
    )
    return {e["handle"]: e for e in json.loads(out)["entities"]}


def test_query_frames_the_bubble_not_the_bare_anchor(rows):
    for handle, name in STALE.items():
        row = rows[handle]
        assert row["multileader"]["content_type"] == "block", name
        cx, cy = row["multileader"]["content_at"]
        x0, y0, x1, y1 = row["bbox"]
        # The bubble surrounds its anchor, so the anchor is never an edge of the frame.
        assert x0 < cx - 1.0 and cx + 1.0 < x1, (name, row["bbox"], (cx, cy))
        assert y0 < cy - 1.0 and cy + 1.0 < y1, (name, row["bbox"], (cx, cy))

    row = rows[0x323C]
    cx, cy = row["multileader"]["content_at"]
    x0, y0, x1, y1 = row["bbox"]
    # Placed at group 15 and scale 24, not at group 47's stale X (473.017).
    assert x1 >= cx + BUBBLE_R - 0.05, row["bbox"]
    assert y1 >= cy + BUBBLE_R - 0.05, row["bbox"]


def test_render_places_the_block_instead_of_skipping_it(rows, tmp_path):
    trace = tmp_path / "trace.jsonl"
    labels_json = tmp_path / "labels.json"
    env = dict(os.environ, CADPEEK_TRACE_JSONL=str(trace))
    # Default size: at 480 px the detail number is too small to count as a drawn label.
    _run("render", FIXTURE, "-o", tmp_path / "model.png", "--layout", "Model",
         "--labels-json", labels_json, "--json", env=env)

    # Positive: each block's _DetailCallout values (the detail number and "A-05") are
    # drawn at its own group 15 anchor.
    # The ATTRIB labels carry the block's ATTDEF handles, so they are matched by position;
    # a skipped block draws none of them (the leader and its bare anchor have no text).
    labels = [l for l in json.loads(labels_json.read_text())["labels"] if l["etype"] == "ATTRIB"]
    for handle, name in STALE.items():
        cx, cy = rows[handle]["multileader"]["content_at"]
        _, y0, _, y1 = rows[handle]["bbox"]
        texts = sorted(
            l["text"]
            for l in labels
            if abs(l["world_xy"][0] - cx) <= 0.05 and y0 <= l["world_xy"][1] <= y1
        )
        assert "A-05" in texts and len(texts) == 2, (name, (cx, cy), texts)

    # Negative: no block_skip for these handles, read from a trace that is really written.
    assert trace.is_file(), "trace not written"
    nodes, skips = set(), []
    for line in trace.read_text().splitlines():
        try:
            ev = json.loads(line)
        except ValueError:
            continue
        nodes.add(ev.get("node"))
        if ev.get("node") == "render.block_skip":
            skips.append((ev["data"].get("handle"), ev["data"].get("reason")))
    assert "render.summary" in nodes, sorted(n for n in nodes if n)
    stale = [s for s in skips if s[0] in STALE.values()]
    assert not stale, stale
