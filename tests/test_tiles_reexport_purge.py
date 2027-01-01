"""Re-exporting `render --tiles` into an existing directory purges the previous export (#1293).

Tiles the new run culls or renders empty are never written, so any same-named file left by the
earlier export would be served by the viewer's `{z}/{x}/{y}` template. Only outputs the previous
`tilemap.json` lists may be removed; anything else in the directory is the user's.
"""
import hashlib
import json
import os
from pathlib import Path
import subprocess

import pytest

ezdxf = pytest.importorskip("ezdxf")


def _binary():
    binary = os.environ.get("MAIYULAO_CAD_BIN")
    if not binary:
        binary = Path(__file__).parents[1] / "rust/cadpeek_rs/target/debug/maiyulao-cad"
        if not binary.is_file():
            pytest.skip("Build the CLI or set MAIYULAO_CAD_BIN")
    return str(binary)


def _grid(path, step=5):
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    for i in range(0, 101, step):
        msp.add_line((i, 0), (i, 100))
        msp.add_line((0, i), (100, i))
    doc.saveas(path)
    return path


def _corners(path):
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_line((0, 0), (1, 1))
    msp.add_line((99, 99), (100, 100))
    doc.saveas(path)
    return path


def _render(drawing, out_dir, *extra):
    out = subprocess.check_output(
        [_binary(), "render", str(drawing), "--layout", "Model", "--no-rotate", "--tiles",
         "-o", str(out_dir), "--json", *extra],
        timeout=60,
    )
    return json.loads(out)


def _files(root, suffix):
    return {
        p.relative_to(root).as_posix(): hashlib.sha256(p.read_bytes()).hexdigest()
        for p in root.rglob(f"*{suffix}")
    }


def _listed(root):
    manifest = json.loads((root / "tilemap.json").read_text())
    return {t["path"] for t in manifest.get("tiles_index", [])}


@pytest.fixture
def work(tmp_path):
    (tmp_path / ".git").mkdir()  # Stop CAD context discovery at this fixture.
    return tmp_path


def test_reexport_removes_tiles_the_new_drawing_leaves_empty(work):
    out = work / "tiles"
    first = _render(_grid(work / "a.dxf"), out, "--max-zoom", "3")
    old = _files(out, ".png")
    assert len(old) == first["tile_count"] > 10

    second = _render(_corners(work / "b.dxf"), out, "--max-zoom", "3")
    now = _files(out, ".png")
    assert second["tile_count"] < first["tile_count"]
    assert second["skipped_empty_tiles"] > 0
    assert set(now) == _listed(out), "disk must hold exactly the tiles tilemap.json lists"
    assert len(now) == second["tile_count"]
    assert not second.get("degraded", False)


def test_lower_max_zoom_reexport_drops_deeper_levels(work):
    out = work / "tiles"
    drawing = _grid(work / "a.dxf")
    _render(drawing, out, "--max-zoom", "4")
    assert (out / "4").is_dir()
    second = _render(drawing, out, "--max-zoom", "2")
    assert second["max_zoom"] == 2
    assert not (out / "3").exists() and not (out / "4").exists()
    assert set(_files(out, ".png")) == _listed(out)


def test_geojson_reexport_drops_previous_raster_viewer(work):
    out = work / "tiles"
    _render(_grid(work / "a.dxf"), out, "--max-zoom", "2")
    assert _files(out, ".png") and (out / "index.html").is_file()
    _render(_grid(work / "a.dxf"), out, "--format", "geojson")
    assert _files(out, ".png") == {}
    assert not (out / "index.html").exists()
    assert (out / "features.geojson").is_file()
    assert not [p for p in out.iterdir() if p.is_dir()], "emptied tile dirs are pruned"


def test_raster_reexport_drops_previous_geojson(work):
    out = work / "tiles"
    _render(_grid(work / "a.dxf"), out, "--format", "geojson")
    assert (out / "features.geojson").is_file()
    _render(_grid(work / "a.dxf"), out, "--max-zoom", "1")
    assert not (out / "features.geojson").exists()
    assert set(_files(out, ".png")) == _listed(out)


def test_identical_reexport_keeps_every_tile_byte_for_byte(work):
    out = work / "tiles"
    drawing = _grid(work / "a.dxf")
    _render(drawing, out, "--max-zoom", "3")
    before = _files(out, ".png")
    _render(drawing, out, "--max-zoom", "3")
    assert _files(out, ".png") == before


def test_files_the_previous_manifest_does_not_list_survive(work):
    out = work / "tiles"
    _render(_grid(work / "a.dxf"), out, "--max-zoom", "2")
    user_tile = out / "9" / "9" / "9.png"
    user_tile.parent.mkdir(parents=True)
    user_tile.write_bytes(b"user")
    (out / "notes.txt").write_text("keep")
    (out / "features.geojson").write_text("{}")  # not listed by a raster manifest
    _render(_corners(work / "b.dxf"), out, "--max-zoom", "2")
    assert user_tile.read_bytes() == b"user"
    assert (out / "notes.txt").read_text() == "keep"
    assert (out / "features.geojson").read_text() == "{}"


def test_directory_without_tilemap_is_never_purged(work):
    out = work / "tiles"
    strays = {}
    for rel in ("1/0/0.png", "1/0/1.png", "1/1/0.png", "1/1/1.png"):
        p = out / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_bytes(b"pre-existing")
        strays[rel] = p
    (out / "features.geojson").write_text("mine")
    _render(_corners(work / "b.dxf"), out, "--max-zoom", "1")
    untouched = [rel for rel in strays if rel not in _listed(out)]
    assert untouched, "the corner drawing must leave some z=1 tile empty"
    for rel in untouched:
        assert strays[rel].read_bytes() == b"pre-existing"
    assert (out / "features.geojson").read_text() == "mine"


def test_tampered_tilemap_cannot_reach_outside_the_export(work):
    out = work / "tiles"
    out.mkdir()
    outside = work / "outside.png"
    outside.write_bytes(b"x")
    (out / "tilemap.json").write_text(json.dumps({
        "format": "png",
        "geojson_path": "../outside.png",
        "index_html_path": "../outside.png",
        "tiles_index": [{"z": 0, "x": 0, "y": 0, "path": "../../outside.png"}],
    }))
    _render(_corners(work / "b.dxf"), out, "--max-zoom", "1")
    assert outside.read_bytes() == b"x"


def test_unremovable_stale_tile_is_a_registered_degradation(work):
    out = work / "tiles"
    _render(_grid(work / "a.dxf"), out, "--max-zoom", "2")
    first = _listed(out)
    probe = work / "probe"
    _render(_corners(work / "b.dxf"), probe, "--max-zoom", "2")
    culled = sorted(first - _listed(probe))
    assert culled, "the corner drawing must cull a tile the grid drawing wrote"
    squatter = out / culled[0]
    squatter.unlink()
    squatter.mkdir()
    (squatter / "keep").write_text("never descended into")

    second = _render(_corners(work / "b.dxf"), out, "--max-zoom", "2")
    assert second["degraded"] is True
    assert second["degraded_reasons"] == ["stale_tile_outputs_not_purged(1)"]
    codes = [h["reason_code"] for h in second["degraded_hints"]]
    assert codes == ["stale_tile_outputs_not_purged"], "must not fall back to unclassified"
    assert (squatter / "keep").read_text() == "never descended into"


def _stale_reasons(result):
    return [r for r in result.get("degraded_reasons", []) if r.startswith("stale_tile_outputs_not_purged")]


def test_unreadable_tilemap_is_reported_then_replaced(work):
    out = work / "tiles"
    out.mkdir()
    (out / "tilemap.json").write_text("not json")
    first = _render(_corners(work / "b.dxf"), out, "--max-zoom", "1")
    assert _stale_reasons(first) == ["stale_tile_outputs_not_purged(manifest_unreadable)"]
    codes = {h["reason_code"] for h in first["degraded_hints"]}
    assert "stale_tile_outputs_not_purged" in codes, "must not fall back to unclassified"
    # The run published a real manifest in its place, so the next re-export is clean again.
    assert set(_files(out, ".png")) == _listed(out)
    second = _render(_corners(work / "b.dxf"), out, "--max-zoom", "1")
    assert _stale_reasons(second) == []


@pytest.mark.skipif(os.name != "posix" or os.geteuid() == 0, reason="needs POSIX permissions as non-root")
def test_failed_manifest_publish_purges_nothing(work):
    out = work / "tiles"
    _render(_grid(work / "a.dxf"), out, "--max-zoom", "2")
    manifest_before = (out / "tilemap.json").read_bytes()
    tiles_before = _files(out, ".png")
    probe = work / "probe"
    _render(_corners(work / "b.dxf"), probe, "--max-zoom", "2")
    culled = set(tiles_before) - _listed(probe)
    assert culled, "the corner drawing must cull a tile the grid drawing wrote"
    # Tile directories stay writable, but no new tilemap.json can be published in the root.
    out.chmod(0o555)
    try:
        run = subprocess.run(
            [_binary(), "render", str(work / "b.dxf"), "--layout", "Model", "--no-rotate", "--tiles",
             "-o", str(out), "--json", "--max-zoom", "2"],
            capture_output=True, timeout=60,
        )
    finally:
        out.chmod(0o755)
    assert run.returncode != 0
    assert (out / "tilemap.json").read_bytes() == manifest_before
    survivors = _files(out, ".png")
    for rel in culled:
        assert survivors.get(rel) == tiles_before[rel], f"{rel} was purged before the manifest was published"
