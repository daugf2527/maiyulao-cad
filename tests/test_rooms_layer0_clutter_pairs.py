"""#1316: layer-0 clutter beside single-line walls must not switch the plan to pair closure.

On a plan without wall layers (everything on layer 0, as in a flattened or PDF-imported
plan), Step 1 pairs any two parallel lines whose offset lies in the wall-thickness band. A
smoke-detector stroke 150 mm from the outline, a radiator 100 mm off the wall, or the two
long sides of a wardrobe outline used to form such a pair, and one pair switched the whole
single-line plan to double-line closure: the 80 m2 hall of T3A-03 vanished with
`degraded=false`. Pairs now count as double-line evidence only when both faces are mostly
wall faces and the pairs join into a network that can enclose a room. Free-floating symbol
strokes shorter than a doorway are no longer single-line walls, so they cannot be bridged
into 2 m x 2 m ghost rooms, while a pier floating between two doorways on the wall line
stays a wall under every rule pack. A plan that names a room but closes none is reported
degraded.
"""

from __future__ import annotations

import json
import os
import subprocess
from pathlib import Path

import ezdxf
import pytest

ROOT = Path(__file__).resolve().parent.parent
FIX03 = ROOT / "tests/fixtures/takeoff_bench/03_layer0_exploded_symbols.dxf"
HALL = (0.0, 0.0, 10000.0, 8000.0)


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


def _measure(path: Path) -> dict:
    proc = subprocess.run(
        [_cad_bin(), "measure", str(path), "--rooms", "--json"],
        capture_output=True,
        text=True,
        timeout=60,
        check=False,
    )
    assert proc.returncode == 0, proc.stderr
    out = json.loads(proc.stdout)
    assert out.get("ok"), proc.stdout[:800]
    return out


def _rooms_in(out: dict, box: tuple[float, float, float, float]) -> list[tuple[str | None, float]]:
    """Rooms whose bounding box lies inside `box` (the hall), as (name, area_m2)."""
    x0, y0, x1, y1 = box
    rooms = []
    for r in out["rooms"]:
        bx0, by0, bx1, by1 = r["bbox"]
        if bx0 >= x0 - 1 and by0 >= y0 - 1 and bx1 <= x1 + 1 and by1 <= y1 + 1:
            rooms.append((r.get("name"), r["area_m2"]))
    return rooms


def _hall(tmp_path: Path, name: str, extra) -> Path:
    """10 m x 8 m single-line hall, everything on layer 0."""
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4
    m = doc.modelspace()
    m.add_lwpolyline([(0, 0), (10000, 0), (10000, 8000), (0, 8000)], close=True, dxfattribs={"layer": "0"})
    m.add_text("大厅", dxfattribs={"layer": "0", "height": 300}).set_placement((4600, 3900))
    extra(m)
    path = tmp_path / f"{name}.dxf"
    doc.saveas(path)
    return path


def _rect(m, x: float, y: float, w: float, h: float) -> None:
    m.add_lwpolyline([(x, y), (x + w, y), (x + w, y + h), (x, y + h)], close=True, dxfattribs={"layer": "0"})


def _smoke(m, cx: float, cy: float, r: float = 150.0) -> None:
    m.add_circle((cx, cy), r, dxfattribs={"layer": "0"})
    m.add_line((cx - r, cy), (cx + r, cy), dxfattribs={"layer": "0"})
    m.add_line((cx, cy - r), (cx, cy + r), dxfattribs={"layer": "0"})


def test_t3a03_layer0_hall_survives_wall_touching_symbols() -> None:
    out = _measure(FIX03)
    meta = out["rooms_meta"]
    assert meta["wall_pairs_detected"] == 0, meta
    inside = _rooms_in(out, HALL)
    assert [n for n, _ in inside] == ["大厅"], inside
    assert inside[0][1] == pytest.approx(80.0, rel=0.05), inside


@pytest.mark.parametrize(
    "name, extra",
    [
        ("radiator_100mm_off_wall", lambda m: _rect(m, 3000, 100, 1000, 80)),
        ("smoke_touching_walls", lambda m: (_smoke(m, 150, 4000), _smoke(m, 5000, 7850))),
        (
            "six_floating_smoke_symbols",
            lambda m: [_smoke(m, x, y) for x in (2000, 5000, 8000) for y in (2000, 6000)],
        ),
        ("large_floating_symbol", lambda m: _smoke(m, 2000, 2000, r=240)),
    ],
)
def test_layer0_clutter_neither_empties_nor_splits_the_hall(tmp_path: Path, name: str, extra) -> None:
    out = _measure(_hall(tmp_path, name, extra))
    assert out["rooms_meta"]["wall_pairs_detected"] == 0, out["rooms_meta"]
    inside = _rooms_in(out, HALL)
    assert [n for n, _ in inside] == ["大厅"], out["rooms"]
    assert inside[0][1] == pytest.approx(80.0, abs=0.01), out["rooms"]
    assert not out["degraded"], out["degraded_reasons"]


@pytest.mark.parametrize(
    "name, extra, footprint_m2",
    [
        ("wardrobe_400_against_wall", lambda m: _rect(m, 0, 2000, 400, 2400), 0.96),
        ("counter_450_in_corner", lambda m: _rect(m, 0, 0, 2400, 450), 1.08),
    ],
)
def test_layer0_furniture_outline_against_wall_keeps_the_hall(
    tmp_path: Path, name: str, extra, footprint_m2: float
) -> None:
    out = _measure(_hall(tmp_path, name, extra))
    assert out["rooms_meta"]["wall_pairs_detected"] == 0, out["rooms_meta"]
    halls = [a for n, a in _rooms_in(out, HALL) if n == "大厅"]
    assert len(halls) == 1, out["rooms"]
    # The outline closes against the wall, so the hall keeps everything but its footprint.
    assert 80.0 - footprint_m2 - 0.01 <= halls[0] <= 80.0, out["rooms"]


def test_layer0_double_line_plan_still_pairs_its_walls(tmp_path: Path) -> None:
    """Counter-case: a real double-line plan exploded on layer 0 keeps pair closure."""
    t, bay = 240.0, 3600.0
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4
    m = doc.modelspace()
    _rect(m, -t / 2, -t / 2, 2 * bay + t, bay + t)
    for i, label in enumerate(("办公室", "会议室")):
        _rect(m, i * bay + t / 2, t / 2, bay - t, bay - t)
        m.add_text(label, dxfattribs={"layer": "0", "height": 250}).set_placement((i * bay + 1200, 1700))
    path = tmp_path / "double_line_layer0.dxf"
    doc.saveas(path)
    out = _measure(path)
    assert out["rooms_meta"]["wall_pairs_detected"] > 0, out["rooms_meta"]
    got = sorted((r.get("name"), r["area_m2"]) for r in out["rooms"])
    side = (bay - t) / 1000.0
    assert [n for n, _ in got] == ["会议室", "办公室"], got
    for _, area in got:
        assert area == pytest.approx(side * side, abs=0.01), got


@pytest.mark.parametrize("explode", [False, True], ids=["outlines", "lines"])
def test_layer0_room_with_doorways_at_opposite_corners_keeps_pair_closure(tmp_path: Path, explode: bool) -> None:
    """Counter-case: doorways at the bottom-left and top-right corners split an isolated
    double-line room into two L-shaped wall runs of two strips each that touch nowhere.

    Each run stops a doorway short of the other's face, so the runs are still one wall
    network: the room keeps pair closure and its 4 m x 3 m clear area, instead of dropping
    to single-line closure, which only outlines the two wall bodies as 1.58 m2 ghost rooms.
    """
    t, door = 240.0, 900.0
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4
    m = doc.modelspace()
    runs = (
        [(-t, -t), (0, -t), (0, 3000), (4000 - door, 3000), (4000 - door, 3000 + t), (-t, 3000 + t)],
        [(door, -t), (4000 + t, -t), (4000 + t, 3000 + t), (4000, 3000 + t), (4000, 0), (door, 0)],
    )
    for pts in runs:
        if explode:
            for a, b in zip(pts, pts[1:] + pts[:1]):
                m.add_line(a, b, dxfattribs={"layer": "0"})
        else:
            m.add_lwpolyline(pts, close=True, dxfattribs={"layer": "0"})
    m.add_arc((door, 0), door, 90, 180, dxfattribs={"layer": "0"})
    m.add_line((door, 0), (door, door), dxfattribs={"layer": "0"})
    m.add_arc((4000 - door, 3000), door, 270, 360, dxfattribs={"layer": "0"})
    m.add_line((4000 - door, 3000), (4000 - door, 3000 - door), dxfattribs={"layer": "0"})
    m.add_text("办公室", dxfattribs={"layer": "0", "height": 250}).set_placement((1700, 1400))
    path = tmp_path / f"diagonal_corner_doors_{'lines' if explode else 'outlines'}.dxf"
    doc.saveas(path)
    out = _measure(path)
    assert out["rooms_meta"]["wall_pairs_detected"] == 4, out["rooms_meta"]
    got = [(r.get("name"), r["area_m2"]) for r in out["rooms"]]
    assert [n for n, _ in got] == ["办公室"], got
    assert got[0][1] == pytest.approx(12.0, abs=0.01), got


def _framed_plan(tmp_path: Path, name: str, column: float, column_layer: str) -> Path:
    """Two 6 m bays of 240 mm infill walls on layer 0, broken at every column.

    Every wall run stops at the column faces, so no two wall strips touch: they only meet
    through the columns (on `column_layer`).
    """
    bay, t, h = 6000.0, 240.0, column / 2
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4
    m = doc.modelspace()
    for i in range(3):
        for j in range(2):
            m.add_lwpolyline(
                [(i * bay - h, j * bay - h), (i * bay + h, j * bay - h), (i * bay + h, j * bay + h), (i * bay - h, j * bay + h)],
                close=True,
                dxfattribs={"layer": column_layer},
            )
    for j in range(2):
        for i in range(2):
            for dy in (-t / 2, t / 2):
                m.add_line((i * bay + h, j * bay + dy), ((i + 1) * bay - h, j * bay + dy), dxfattribs={"layer": "0"})
    for i in range(3):
        for dx in (-t / 2, t / 2):
            m.add_line((i * bay + dx, h), (i * bay + dx, bay - h), dxfattribs={"layer": "0"})
    for i, label in enumerate(("办公室", "会议室")):
        m.add_text(label, dxfattribs={"layer": "0", "height": 250}).set_placement((i * bay + 2500, 2900))
    path = tmp_path / f"{name}.dxf"
    doc.saveas(path)
    return path


def test_layer0_infill_walls_broken_at_column_layer_columns_keep_pair_closure(tmp_path: Path) -> None:
    """Counter-case: wall strips that only meet through columns are still a double-line plan.

    Each bay keeps its 5.76 m square minus the four 80 mm column corners, as before #1316.
    """
    out = _measure(_framed_plan(tmp_path, "framed_column_layer", 400.0, "COLUMN"))
    assert out["rooms_meta"]["wall_pairs_detected"] == 7, out["rooms_meta"]
    got = sorted((r.get("name"), r["area_m2"]) for r in out["rooms"])
    assert [n for n, _ in got] == ["会议室", "办公室"], got
    clear = (6000 - 240) ** 2 - 4 * (200 - 120) ** 2
    for _, area in got:
        assert area == pytest.approx(clear / 1e6, abs=0.01), got


@pytest.mark.parametrize(
    "column, column_layer, no_lexicons",
    [
        (400.0, "COLUMN", True),  # column layer not recognised: its outlines are candidates
        (600.0, "0", False),  # layer-0 columns wider than any wall: their sides never pair
        (800.0, "0", True),
    ],
)
def test_layer0_infill_walls_broken_at_unpaired_columns_keep_their_pairs(
    tmp_path: Path, monkeypatch: pytest.MonkeyPatch, column: float, column_layer: str, no_lexicons: bool
) -> None:
    """Counter-case: without a column layer the wall pairs must not be cleared either."""
    if no_lexicons:
        monkeypatch.setenv("MAIYULAO_DISABLE_DOMAIN_LEXICONS", "1")
    out = _measure(_framed_plan(tmp_path, f"framed_{int(column)}_{column_layer}", column, column_layer))
    assert out["rooms_meta"]["wall_pairs_detected"] == 7, out["rooms_meta"]


INDUSTRIAL_RULES = "[takeoff.room_closure]\ndoor_min_mm = 2500.0\ndoor_max_mm = 6000.0\n"


def _hall_with_doorways(tmp_path: Path, name: str, bottom, rules: str | None = None, layer: str = "0") -> Path:
    """10 m x 8 m single-line hall whose bottom wall is the runs `bottom` (x0, x1) on y = 0."""
    d = tmp_path / name
    d.mkdir()
    if rules:
        (d / ".maiyulao-context.toml").write_text(rules, encoding="utf-8")
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4
    m = doc.modelspace()
    m.add_lwpolyline([(10000, 0), (10000, 8000), (0, 8000), (0, 0)], dxfattribs={"layer": layer})
    for x0, x1 in bottom:
        m.add_line((x0, 0), (x1, 0), dxfattribs={"layer": layer})
    m.add_text("大厅", dxfattribs={"layer": "0", "height": 300}).set_placement((4600, 3900))
    path = d / "hall.dxf"
    doc.saveas(path)
    return path


@pytest.mark.parametrize(
    "name, bottom, rules, layer",
    [
        # door 1500 / pier 400 / door 1500: wall ends 3400 apart without the pier.
        ("default_layer0", [(0, 3000), (4500, 4900), (6400, 10000)], None, "0"),
        # door 3000 / pier 1000 / door 3000 under g_min 2500: ends 7000 apart without it.
        ("industrial_layer0", [(0, 1000), (4000, 5000), (8000, 10000)], INDUSTRIAL_RULES, "0"),
        # Explicit wall layer: only wall-layer strokes are candidates there.
        ("default_wall_layer", [(0, 3000), (4500, 4900), (6400, 10000)], None, "A-WALL"),
        ("industrial_wall_layer", [(0, 1000), (4000, 5000), (8000, 10000)], INDUSTRIAL_RULES, "A-WALL"),
    ],
)
def test_pier_between_two_doorways_closes_the_hall(tmp_path: Path, name: str, bottom, rules, layer) -> None:
    """A floating pier on the wall line between two doorways is a wall, not a symbol stroke."""
    out = _measure(_hall_with_doorways(tmp_path, name, bottom, rules, layer))
    inside = _rooms_in(out, HALL)
    assert [n for n, _ in inside] == ["大厅"], out["rooms"]
    assert inside[0][1] == pytest.approx(80.0, abs=0.01), out["rooms"]
    assert out["rooms_meta"]["virtual_bridges_inserted"] >= 2, out["rooms_meta"]
    assert not any(r.startswith("virtual_rooms_named_plan_closed_no_room") for r in out["degraded_reasons"]), out


def test_floating_stroke_off_the_wall_line_bridges_no_doorway(tmp_path: Path) -> None:
    """Counter-case: the same 400 mm stroke 1 m inside the hall is no pier, so the 3400 gap stays open."""
    path = _hall_with_doorways(tmp_path, "off_line", [(0, 3000), (6400, 10000)])
    doc = ezdxf.readfile(path)
    doc.modelspace().add_line((4500, 1000), (4900, 1000), dxfattribs={"layer": "0"})
    doc.saveas(path)
    out = _measure(path)
    assert _rooms_in(out, HALL) == [], out["rooms"]
    assert any(r.startswith("virtual_rooms_named_plan_closed_no_room") for r in out["degraded_reasons"]), out


# An open outline with too few strokes to attempt closure (3, the early exit) and one with
# enough strokes to attempt it and fail (4): both must report the named-but-unclosed plan.
OPEN_OUTLINES = {
    "3_strokes": [(0, 8000), (0, 0), (10000, 0), (10000, 8000)],
    "4_strokes": [(0, 8000), (0, 0), (10000, 0), (10000, 8000), (9000, 8000)],
}


@pytest.mark.parametrize("outline", OPEN_OUTLINES.values(), ids=OPEN_OUTLINES.keys())
def test_named_plan_that_closes_no_room_is_degraded(tmp_path: Path, outline: list) -> None:
    """An open single-line outline names a hall but encloses nothing: say so."""
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4
    m = doc.modelspace()
    m.add_lwpolyline(outline, dxfattribs={"layer": "0"})
    m.add_text("大厅", dxfattribs={"layer": "0", "height": 300}).set_placement((4600, 3900))
    path = tmp_path / "open_named.dxf"
    doc.saveas(path)
    out = _measure(path)
    assert out["rooms_count"] == 0, out["rooms"]
    assert out["degraded"], out
    assert any(r.startswith("virtual_rooms_named_plan_closed_no_room") for r in out["degraded_reasons"]), out


@pytest.mark.parametrize("outline", OPEN_OUTLINES.values(), ids=OPEN_OUTLINES.keys())
def test_unnamed_open_linework_stays_undegraded(tmp_path: Path, outline: list) -> None:
    """Counter-case: linework that names no room is not a failed plan."""
    doc = ezdxf.new("R2010")
    doc.header["$INSUNITS"] = 4
    m = doc.modelspace()
    m.add_lwpolyline(outline, dxfattribs={"layer": "0"})
    path = tmp_path / "open_unnamed.dxf"
    doc.saveas(path)
    out = _measure(path)
    assert out["rooms_count"] == 0, out["rooms"]
    assert not any(r.startswith("virtual_rooms_named_plan_closed_no_room") for r in out["degraded_reasons"]), out

