"""Deterministic synthetic drawings for the agent A/B geometric-audit tasks (eval-only, never shipped).

Each generator writes one DXF with defects injected at fixed positions, so the expected answers in
tests/fixtures/eval_agent_ab_tasks.jsonl are true by construction (no CLI involved).

    python3 scripts/eval/agent_ab/gen_fixtures.py <name> <out_dir>
"""
from __future__ import annotations

import sys
from pathlib import Path

import ezdxf


def _doc():
    doc = ezdxf.new("R2010", setup=True)
    doc.header["$INSUNITS"] = 4  # millimeters
    return doc


def unclosed_room(out_dir: Path) -> Path:
    """Six 3000x3000 rooms drawn as four LINEs each; R102 has a 5 mm gap, R105 an 8 mm gap."""
    doc = _doc()
    for name in ("A-WALL", "A-ROOM"):
        doc.layers.add(name)
    msp = doc.modelspace()
    gaps = {"R102": 5.0, "R105": 8.0}
    for i in range(6):
        name = f"R10{i + 1}"
        x0, y0 = (i % 3) * 4000.0, (i // 3) * 4000.0
        corners = [(x0, y0), (x0 + 3000, y0), (x0 + 3000, y0 + 3000), (x0, y0 + 3000)]
        for k in range(4):
            a, b = corners[k], corners[(k + 1) % 4]
            if k == 2 and name in gaps:  # shorten the top edge so it stops short of the corner
                b = (b[0] + gaps[name], b[1])
            msp.add_line(a, b, dxfattribs={"layer": "A-WALL"})
        msp.add_text(name, height=250, dxfattribs={"layer": "A-ROOM", "insert": (x0 + 1200, y0 + 1400)})
    path = out_dir / "unclosed-rooms.dxf"
    doc.saveas(path)
    return path


def duplicate_walls(out_dir: Path) -> Path:
    """Wall lines on three layers; A-WALL and S-WALL contain exact duplicates (one reversed),
    A-PART has a parallel line 50 mm away that is NOT a duplicate."""
    doc = _doc()
    for name in ("A-WALL", "S-WALL", "A-PART"):
        doc.layers.add(name)
    msp = doc.modelspace()
    walls = {
        "A-WALL": [((0, 0), (6000, 0)), ((6000, 0), (6000, 4000)), ((6000, 4000), (0, 4000)), ((0, 4000), (0, 0))],
        "S-WALL": [((8000, 0), (8000, 4000)), ((8000, 4000), (12000, 4000))],
        "A-PART": [((3000, 0), (3000, 4000))],
    }
    for layer, segs in walls.items():
        for a, b in segs:
            msp.add_line(a, b, dxfattribs={"layer": layer})
    msp.add_line((0, 0), (6000, 0), dxfattribs={"layer": "A-WALL"})           # exact duplicate
    msp.add_line((0, 4000), (6000, 4000), dxfattribs={"layer": "A-WALL"})     # duplicate, reversed direction
    msp.add_line((12000, 4000), (8000, 4000), dxfattribs={"layer": "S-WALL"})  # duplicate, reversed direction
    msp.add_line((3050, 0), (3050, 4000), dxfattribs={"layer": "A-PART"})     # 50 mm off: not a duplicate
    path = out_dir / "duplicate-walls.dxf"
    doc.saveas(path)
    return path


def fake_dimensions(out_dir: Path) -> Path:
    """Eight horizontal linear dimensions; two display overridden values that disagree with the
    geometry ("1500" over 1000, "2100" over 2400) and one override that matches ("3000" over 3000)."""
    doc = _doc()
    doc.layers.add("A-DIM")
    msp = doc.modelspace()
    spans = [(1000, "1500"), (2400, "2100"), (3000, "3000"), (1200, None), (1800, None), (900, None),
             (2700, None), (600, None)]
    x = 0.0
    for length, override in spans:
        attribs = {"layer": "A-DIM"}
        dim = msp.add_linear_dim(base=(x, -500), p1=(x, 0), p2=(x + length, 0),
                                 text=override if override else "<>", dxfattribs=attribs)
        dim.render()
        x += length
    path = out_dir / "fake-dimensions.dxf"
    doc.saveas(path)
    return path


GENERATORS = {"unclosed_room": unclosed_room, "duplicate_walls": duplicate_walls, "fake_dimensions": fake_dimensions}


def build(name: str, out_dir: Path) -> Path:
    out_dir.mkdir(parents=True, exist_ok=True)
    return GENERATORS[name](out_dir)


if __name__ == "__main__":
    print(build(sys.argv[1], Path(sys.argv[2])))
