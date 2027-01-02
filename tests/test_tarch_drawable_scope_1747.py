"""#1747: TianZheng (`TCH_*`) decoding follows the drawable ModelSpace scene.

`measure --rooms` and `audit --domain aec` must not pick up TianZheng walls or axes on frozen /
turned-off layers, flagged invisible (DXF 60=1), in PaperSpace, or inside block definitions that
are never inserted; walls inside an inserted block are placed by that INSERT's transform.
"""

import json
import os
import subprocess
from pathlib import Path

import pytest

ezdxf = pytest.importorskip("ezdxf")

REPO = Path(__file__).resolve().parents[1]
ROOM_WALLS = [(0, 0, 6000, 0), (6000, 0, 6000, 5000), (6000, 5000, 0, 5000), (0, 5000, 0, 0)]


def cad_bin() -> str:
    env_bin = os.environ.get("MAIYULAO_CAD_BIN") or os.environ.get("CAD_BIN")
    if env_bin:
        return env_bin
    root = REPO / "rust/cadpeek_rs/target"
    return str(max(root.glob("*/maiyulao-cad"), key=lambda p: p.stat().st_mtime_ns))


def cli_json(*args):
    proc = subprocess.run([cad_bin(), *args, "--json"], capture_output=True, text=True, timeout=120)
    assert proc.returncode == 0, proc.stderr[-1200:]
    return json.loads(proc.stdout)


def tch(cls, handle, owner, layer, seg, *, paper=False, invisible=False):
    x1, y1, x2, y2 = seg
    s = f"  0\n{cls}\n  5\n{handle}\n330\n{owner}\n100\nAcDbEntity\n"
    if paper:
        s += " 67\n1\n"
    s += f"  8\n{layer}\n"
    if invisible:
        s += " 60\n1\n"
    s += f" 10\n{x1:.1f}\n 20\n{y1:.1f}\n 11\n{x2:.1f}\n 21\n{y2:.1f}\n"
    return s + (" 43\n240.0\n" if cls == "TCH_WALL" else "")


def room_walls(owner, layer, **kw):
    return "".join(tch("TCH_WALL", f"FA{i}", owner, layer, seg, **kw) for i, seg in enumerate(ROOM_WALLS, 1))


def build(tmp_path: Path, factor: str) -> Path:
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4
    doc.layers.add("FROZEN_WALL").freeze()
    doc.layers.add("OFF_WALL").off()
    doc.layers.add("OFF_AXIS").off()
    msp = doc.modelspace()
    msp.add_line((50000, 50000), (52000, 50000))
    doc.blocks.new("UNUSED_BLK").add_line((0, 0), (10, 0))
    doc.blocks.new("MOVED_BLK").add_line((0, 0), (10, 0))
    if factor == "inserted_moved_block":
        msp.add_blockref("MOVED_BLK", (20000, 30000), dxfattribs={"rotation": 90})
    ms = doc.block_records.get("*Model_Space").dxf.handle
    ps = doc.block_records.get("*Paper_Space").dxf.handle
    plain = tmp_path / f"{factor}.base.dxf"
    doc.saveas(str(plain))
    text = plain.read_text(encoding="utf-8")

    def into_block(name: str, owner: str) -> str:
        at = text.index("  0\nENDBLK", text.index(f"\n{name}\n", text.index("BLOCKS")))
        return text[:at] + room_walls(owner, "0") + text[at:]

    entities = ""
    if factor == "visible":
        entities = room_walls(ms, "WALL")
    elif factor == "frozen_layer":
        entities = room_walls(ms, "FROZEN_WALL")
    elif factor == "off_layer":
        entities = room_walls(ms, "OFF_WALL")
    elif factor == "invisible_entity":
        entities = room_walls(ms, "WALL", invisible=True)
    elif factor == "paperspace_entity":
        entities = room_walls(ps, "WALL", paper=True)
    elif factor == "off_layer_axis":
        entities = tch("TCH_AXIS", "FB1", ms, "OFF_AXIS", (0, -1000, 0, 8000))
        entities += tch("TCH_AXIS", "FB2", ms, "OFF_AXIS", (-1000, 0, 8000, 0))
    elif factor in ("uninserted_block", "inserted_moved_block"):
        name = "UNUSED_BLK" if factor == "uninserted_block" else "MOVED_BLK"
        text = into_block(name, doc.block_records.get(name).dxf.handle)
    if entities:
        at = text.index("  0\nENDSEC", text.index("\nENTITIES\n"))
        text = text[:at] + entities + text[at:]
    out = tmp_path / f"{factor}.dxf"
    out.write_text(text, encoding="utf-8")
    return out


def rooms_and_tarch(path: Path):
    rooms = cli_json("measure", str(path), "--layout", "Model", "--rooms")
    tarch = cli_json("audit", str(path), "--layout", "Model", "--domain", "aec")["aec"]["tarch"]
    return rooms, tarch


def test_visible_modelspace_walls_still_form_a_room_1747(tmp_path: Path):
    rooms, tarch = rooms_and_tarch(build(tmp_path, "visible"))
    assert rooms["rooms_count"] == 1
    assert tarch["walls"] == 4


@pytest.mark.parametrize(
    "factor",
    ["frozen_layer", "off_layer", "invisible_entity", "paperspace_entity", "uninserted_block"],
)
def test_non_drawable_tianzheng_walls_never_reach_rooms_or_audit_1747(tmp_path: Path, factor: str):
    rooms, tarch = rooms_and_tarch(build(tmp_path, factor))
    assert rooms["rooms_count"] == 0, rooms.get("rooms")
    assert tarch["walls"] == 0 and tarch["total_tarch_entities"] == 0, tarch


def test_off_layer_tianzheng_axes_are_not_decoded_1747(tmp_path: Path):
    _, tarch = rooms_and_tarch(build(tmp_path, "off_layer_axis"))
    assert tarch["axes"] == 0 and tarch["entities"] == [], tarch


def test_inserted_block_walls_follow_the_insert_transform_1747(tmp_path: Path):
    rooms, tarch = rooms_and_tarch(build(tmp_path, "inserted_moved_block"))
    assert tarch["walls"] == 4
    for wall in tarch["entities"]:
        for x, y in (wall["start"], wall["end"]):
            assert 15000 - 1e-6 <= x <= 20000 + 1e-6 and 30000 - 1e-6 <= y <= 36000 + 1e-6, wall
    assert rooms["rooms_count"] == 1
    x0, y0, x1, y1 = rooms["rooms"][0]["bbox"]
    for got, want in zip((x0, y0, x1, y1), (15120, 30120, 19880, 35880)):
        assert abs(got - want) <= 1.0, rooms["rooms"][0]["bbox"]
