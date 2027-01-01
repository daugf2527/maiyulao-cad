"""#1342: `door_openings` reports one item per door hole, keeps door-block swing arcs and skips windows.

A 6000 x 4000 room with 200 mm double-line walls has one 900 mm door and one 600 mm window.
The door block's arc used to be dropped as a small fixture, each wall face line of a hole
reported its own virtual bridge, and the window hole was reported as a 600 mm door, so a
900 mm minimum door width rule failed on a drawing whose only door is 900 mm wide.
"""

from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path

import ezdxf
import pytest

ROOT = Path(__file__).resolve().parent.parent

STANDARDS = """[meta]
name = "door-width"

[[compliance_rules]]
id = "GB50016-DOOR-MIN"
target = "door_min_clear_width_mm"
min = 900.0
severity = "error"
"""


def _cad_bin() -> str:
    env_bin = os.environ.get("MAIYULAO_CAD_BIN") or os.environ.get("CAD_BIN")
    if env_bin and Path(env_bin).exists():
        return env_bin
    for rel in (
        "rust/cadpeek_rs/target/debug/maiyulao-cad",
        "rust/cadpeek_rs/target/release/maiyulao-cad",
    ):
        cand = ROOT / rel
        if cand.exists():
            return str(cand)
    pytest.skip("maiyulao-cad binary not built")


# TArch exports its door library blocks as `$DorLib2D$…` and puts doors on its `WINDOW` layer.
TARCH_DOOR = "$DorLib2D$00000001"


def _drawing(tmp_path: Path, *, door: str, window: str, slider: bool = False) -> Path:
    """door: block | block_no_arc | exploded | tarch_block | generic_block_window_layer;
    window: block | exploded | generic_block; slider: add a 900 mm arcless sliding door on the
    `WINDOW` layer in the top wall (#1359 review)."""
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4
    msp = doc.modelspace()
    for name in ("WALL", "DOOR", "WINDOW", "LABEL"):
        doc.layers.add(name)

    def wall(x0: float, y0: float, x1: float, y1: float) -> None:
        msp.add_line((x0, y0), (x1, y1), dxfattribs={"layer": "WALL"})

    for seg in (
        (0, 0, 1000, 0), (1900, 0, 6000, 0), (200, 200, 1000, 200), (1900, 200, 5800, 200),
        (1000, 0, 1000, 200), (1900, 0, 1900, 200),
        (0, 0, 0, 4000), (200, 200, 200, 3800),
        (6000, 0, 6000, 1500), (6000, 2100, 6000, 4000), (5800, 200, 5800, 1500),
        (5800, 2100, 5800, 3800), (5800, 1500, 6000, 1500), (5800, 2100, 6000, 2100),
    ):
        wall(*seg)
    if slider:
        for seg in (
            (0, 4000, 3000, 4000), (3900, 4000, 6000, 4000), (200, 3800, 3000, 3800),
            (3900, 3800, 5800, 3800), (3000, 3800, 3000, 4000), (3900, 3800, 3900, 4000),
        ):
            wall(*seg)
        # Two sliding leaves along the wall, no swing arc.
        msp.add_line((3000, 3870), (3500, 3870), dxfattribs={"layer": "WINDOW"})
        msp.add_line((3400, 3930), (3900, 3930), dxfattribs={"layer": "WINDOW"})
    else:
        wall(0, 4000, 6000, 4000)
        wall(200, 3800, 5800, 3800)

    # 900 mm swing door hinged at (1000, 200), opening into the room.
    if door == "exploded":
        msp.add_line((1000, 200), (1000, 1100), dxfattribs={"layer": "DOOR"})
        msp.add_arc((1000, 200), 900, 0, 90, dxfattribs={"layer": "DOOR"})
    else:
        name, layer = {
            "tarch_block": (TARCH_DOOR, "WINDOW"),
            "generic_block_window_layer": ("D_SWING", "WINDOW"),
        }.get(door, ("M0921", "DOOR"))
        inner = "DOOR" if layer == "DOOR" else "0"
        blk = doc.blocks.new(name)
        blk.add_line((0, 0), (0, 900), dxfattribs={"layer": inner})
        if door != "block_no_arc":
            blk.add_arc((0, 0), 900, 0, 90, dxfattribs={"layer": inner})
        msp.add_blockref(name, (1000, 200), dxfattribs={"layer": layer})

    # 600 mm window: three sash lines across the right wall.
    if window == "exploded":
        for x in (5800, 5900, 6000):
            msp.add_line((x, 1500), (x, 2100), dxfattribs={"layer": "WINDOW"})
    else:
        name = "C0615" if window == "block" else "OPENING_A"
        layer = "WINDOW" if window == "block" else "0"
        blk = doc.blocks.new(name)
        for x in (0, 100, 200):
            blk.add_line((x, 0), (x, 600), dxfattribs={"layer": layer})
        msp.add_blockref(name, (5800, 1500), dxfattribs={"layer": layer})

    msp.add_text("卧室", dxfattribs={"insert": (3000, 2000), "height": 250, "layer": "LABEL"})
    path = tmp_path / f"room_{door}_{window}{'_slider' if slider else ''}.dxf"
    doc.saveas(path)
    return path


def _run(*args: str) -> dict:
    proc = subprocess.run(
        [_cad_bin(), *args, "--json"], capture_output=True, text=True, timeout=60, check=False
    )
    assert proc.returncode == 0, proc.stderr[-2000:]
    return json.loads(proc.stdout)


def _openings(path: Path) -> list[tuple[float, str]]:
    out = _run("measure", str(path), "--rooms")
    assert len(out["rooms"]) == 1, json.dumps(out)[:1500]
    return sorted((d["clear_width_mm"], d["source"]) for d in out["door_openings"])


@pytest.mark.parametrize(
    ("door", "window", "expected"),
    [
        pytest.param("block", "block", [(900.0, "door_arc")], id="door-block-window-block"),
        pytest.param("exploded", "exploded", [(900.0, "door_arc")], id="exploded-door-and-window"),
        pytest.param("block_no_arc", "block", [(900.0, "virtual_bridge")], id="arcless-door-block"),
        # A block that names no kind is still an opening: it must not be dropped as a window.
        pytest.param(
            "block", "generic_block", [(600.0, "virtual_bridge"), (900.0, "door_arc")], id="generic-opening"
        ),
    ],
)
def test_door_openings_one_per_hole_without_windows(
    tmp_path: Path, door: str, window: str, expected: list[tuple[float, str]]
) -> None:
    assert _openings(_drawing(tmp_path, door=door, window=window)) == expected


@pytest.mark.parametrize(
    ("door", "slider", "expected"),
    [
        # A TArch door block on TArch's `WINDOW` layer is a door by its name: its swing arc
        # stays and its hole is no window.
        pytest.param("tarch_block", False, [(900.0, "door_arc")], id="tarch-door-on-window-layer"),
        # A door block whose name says nothing sits on `WINDOW`: its arc still wins.
        pytest.param(
            "generic_block_window_layer", False, [(900.0, "door_arc")], id="generic-door-on-window-layer"
        ),
        # Once `WINDOW` carries a door, an arcless sliding door there keeps its bridge.
        pytest.param(
            "tarch_block",
            True,
            [(900.0, "door_arc"), (900.0, "virtual_bridge")],
            id="tarch-sliding-door-on-window-layer",
        ),
    ],
)
def test_doors_on_tarch_window_layer_stay_doors(
    tmp_path: Path, door: str, slider: bool, expected: list[tuple[float, str]]
) -> None:
    # The named window (`C0615`, also on `WINDOW`) is still skipped.
    assert _openings(_drawing(tmp_path, door=door, window="block", slider=slider)) == expected


def test_window_width_does_not_fail_door_width_rule(tmp_path: Path) -> None:
    path = _drawing(tmp_path, door="block", window="block")
    std = tmp_path / "door_width.toml"
    std.write_text(STANDARDS, encoding="utf-8")
    out = _run("audit", str(path), "--domain", "aec", "--standards", str(std))
    assert [(d["clear_width_mm"], d["source"]) for d in out["aec"]["door_openings"]] == [(900.0, "door_arc")]
    assert out["standards_audit"]["compliance_score"] == 100.0, json.dumps(out["standards_audit"])[:1500]
