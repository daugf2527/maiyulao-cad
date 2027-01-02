"""Unified `measure()` / `render()` / `query()` never drop an option the chosen route cannot use (#1303).

Each facade picks one Rust route by `rooms`/`loops`/`instances` or by the output suffix. An option
that route never reads is refused instead of being dropped, which would return another area,
picture or row set than the one asked for. Where the kernel validates the option (`cad.measure`
rooms, `query_file`, `export_pdf_file`) its own text is raised; where the route has no input for
it the facade raises `InvalidArgs: <route> does not support <option>`, and the two texts it copies
from `RenderRequest::validate_and_route` are pinned to the Rust source below. A `.pdf`/`.svg`
`max_kb` raises the CLI's own `refuse_unused_max_kb` text (pinned below too), so every route that
writes no JPEG refuses it the same way (#1643). `limit`/`min_area`/`max_kb` default to `None`, so an
explicit value, even the old default, counts as set; a failed `cad.*` script raises the exception
type the bindings raise for its text (`_rust_core.raise_cad_error`).
"""
import json
from pathlib import Path

import pytest

ezdxf = pytest.importorskip("ezdxf")
cadpeek = pytest.importorskip("cadpeek")

ROOM = Path(__file__).parent / "fixtures" / "takeoff_bench" / "01_dimlfac10_unitless.dxf"


@pytest.fixture(scope="module")
def plan(tmp_path_factory):
    path = tmp_path_factory.mktemp("facade") / "plan.dxf"
    doc = ezdxf.new("R2013", units=4)
    doc.blocks.new("DOOR").add_line((0, 0), (900, 0))
    doc.blocks.new("WINDOW").add_line((0, 0), (1200, 0))
    m = doc.modelspace()
    m.add_blockref("DOOR", (0, 0))
    m.add_blockref("DOOR", (5000, 0))
    m.add_blockref("WINDOW", (0, 5000))
    m.add_line((0, 0), (10000, 10000))
    doc.saveas(path)
    return path


@pytest.mark.parametrize(("kwargs", "want"), [
    ({"loops": True}, "rooms requires a single layout without other measurement modes"),
    ({"min_area": 1e12}, "unknown field `min_area`"),
    ({"gap_tol": 1.0}, "unknown field `gap_tol`"),
    ({"include_nonplot_layers": True}, "rooms requires visible geometry"),
    ({"include_occluded": True}, "unknown field `include_occluded`"),
    ({"source": "1F"}, "unknown field `source`"),
])
def test_rooms_hands_every_option_to_the_kernel(kwargs, want):
    with pytest.raises(ValueError, match=want.replace("`", ".")):
        cadpeek.measure(ROOM, rooms=True, **kwargs)


def test_rooms_with_its_own_options_still_measures():
    base = cadpeek.measure(ROOM, rooms=True)
    assert base["ok"] and base["rooms_count"] == len(base["rooms"]) == 1
    # Off switches are not "set"; an explicit limit is a room option, whatever its value.
    same = cadpeek.measure(ROOM, rooms=True, loops=False, include_occluded=False, limit=200)
    assert same["rooms_total_area_m2"] == base["rooms_total_area_m2"]
    bare = cadpeek.measure(ROOM, rooms=True, include_vertices=False, limit=1)
    assert bare["rooms_count"] == 1
    box = cadpeek.measure(ROOM, rooms=True, bbox=[-1e9, -1e9, 1e9, 1e9])
    assert box["rooms_total_area_m2"] == base["rooms_total_area_m2"]


@pytest.mark.parametrize("min_area", [0.0, -0.0])
def test_rooms_refuses_min_area_even_at_its_old_default(min_area):
    # `None` is "not set"; an explicit 0.0 (the loops default) is still an option rooms never reads.
    with pytest.raises(ValueError, match="unknown field .min_area."):
        cadpeek.measure(ROOM, rooms=True, min_area=min_area)


def test_rooms_bbox_is_tested_for_none_not_truth():
    np = pytest.importorskip("numpy")
    base = cadpeek.measure(ROOM, rooms=True)
    wide = cadpeek.measure(ROOM, rooms=True, bbox=np.array([-1e9, -1e9, 1e9, 1e9]))
    assert wide["rooms_total_area_m2"] == base["rooms_total_area_m2"]
    with pytest.raises(ValueError):  # an empty box reaches the kernel and is refused, never read as "no box"
        cadpeek.measure(ROOM, rooms=True, bbox=())


def test_script_routes_raise_the_bindings_exception_types(tmp_path):
    missing = tmp_path / "missing.dxf"
    with pytest.raises(FileNotFoundError):
        cadpeek.measure(missing)
    with pytest.raises(FileNotFoundError):
        cadpeek.measure(missing, rooms=True)
    with pytest.raises(FileNotFoundError):
        cadpeek.import_pdf(tmp_path / "missing.pdf", tmp_path / "out.dxf")
    with pytest.raises(ValueError, match="InvalidArgs"):  # refusals keep ValueError
        cadpeek.measure(ROOM, rooms=True, gap_tol=1.0)


def test_loops_refuses_source_and_keeps_its_filters():
    with pytest.raises(ValueError, match="source conflicts with loops"):
        cadpeek.measure(ROOM, loops=True, source="1F")
    everything = cadpeek.measure(ROOM, loops=True)
    nothing = cadpeek.measure(ROOM, loops=True, min_area=1e12)
    assert everything["ok"] and nothing["ok"]
    # `min_area` filters loop rows; a dropped filter would leave the room's loop in `nothing`.
    assert everything["total"] == everything["returned"] == len(everything["loops"]) == 1
    assert nothing["total"] == nothing["returned"] == 0 and nothing["loops"] == []


@pytest.mark.parametrize("kwargs", [
    {"min_area": 5.0}, {"min_area": 0.0}, {"include_vertices": False}, {"limit": 5}, {"limit": 200},
])
def test_stats_refuses_loop_only_options(kwargs):
    with pytest.raises(ValueError, match=f"measure without loops/rooms does not support {next(iter(kwargs))}"):
        cadpeek.measure(ROOM, **kwargs)


def test_stats_accepts_its_own_options():
    assert cadpeek.measure(ROOM, gap_tol=1.0, include_nonplot_layers=True)["ok"]


@pytest.mark.parametrize(("name", "kwargs", "want"), [
    ("a.png", {"plot": True}, "plot requires full layout PDF output"),
    ("a.png", {"plot": True, "stb_layers": {"0": "Thin"}}, "plot requires full layout PDF output"),
    ("a.jpg", {"stb_layers": {"0": "Thin"}}, "stb_layers requires plot"),
    ("a.svg", {"plot": True}, "plot requires full layout PDF output"),
    ("a.svg", {"stb_layers": {"0": "Thin"}}, "stb_layers requires plot"),
    ("a.svg", {"coord_grid": True}, ".svg render does not support coord_grid"),
    ("a.svg", {"font_path": "/nonexistent.ttf"}, ".svg render does not support font_path"),
    ("a.svg", {"max_kb": 50}, "max_kb only applies to JPEG output; .svg output does not use it"),
    ("a.svg", {"max_kb": 98}, "max_kb only applies to JPEG output; .svg output does not use it"),
    ("a.svg", {"max_kb": 50, "coord_grid": True}, "max_kb only applies to JPEG output; .svg output does not use it"),
    ("a.pdf", {"max_kb": 98}, "max_kb only applies to JPEG output; .pdf output does not use it"),
    ("a.pdf", {"max_kb": 0}, "max_kb only applies to JPEG output; .pdf output does not use it"),
    ("a.pdf", {"max_px": 500}, ".pdf render does not support max_px"),
    ("a.pdf", {"max_kb": 50, "max_px": 500}, "max_kb only applies to JPEG output; .pdf output does not use it"),
    ("a.svg", {"plot": True, "max_kb": 50}, "plot requires full layout PDF output"),
    ("a.pdf", {"stb_layers": {"0": "Thin"}}, "stb_layers requires plot"),
])
def test_render_refuses_options_its_output_cannot_use(tmp_path, name, kwargs, want):
    out = tmp_path / name
    with pytest.raises(ValueError, match=want.replace(".", r"\.")):
        cadpeek.render(ROOM, out, **kwargs)
    assert not out.exists()


@pytest.mark.parametrize(("name", "kwargs"), [
    ("a.png", {"coord_grid": True, "max_px": 600}),
    ("a.jpg", {"coord_grid": True, "max_kb": 200, "max_px": 600}),
    ("a.jpg", {"max_kb": 98, "plot": False}),
    ("a.svg", {"max_px": 800, "coord_grid": False}),
    ("a.pdf", {"coord_grid": True}),
])
def test_render_keeps_options_its_output_uses(tmp_path, name, kwargs):
    out = tmp_path / name
    assert cadpeek.render(ROOM, out, **kwargs)["ok"]
    assert out.is_file() and out.stat().st_size > 0


def test_query_instances_matches_the_instance_kernel(plan):
    from cadpeek import _rust_core

    for py, core in [
        (cadpeek.query(plan, instances=True), {}),
        (cadpeek.query(plan, instances=True, block_name="DOOR", layers="0", limit=1, offset=1),
         {"block_filter": "DOOR", "layer_filter": "0", "limit": 1, "offset": 1}),
    ]:
        want = json.loads(_rust_core.block_instances_file(str(plan), **{"limit": 500, **core}))
        assert py == want
    assert cadpeek.query(plan, instances=True, types=["insert"])["total"] == 3
    # Blank entries are no type at all, like blank CSV layers; they must not read as a second type.
    for types in (["  "], ["", " INSERT "], ["insert", "\t"]):
        assert cadpeek.query(plan, instances=True, types=types)["total"] == 3, types


def test_query_instances_honors_counts_and_blocks(plan):
    assert cadpeek.query(plan, instances=True, count_only=True)["total"] == 3
    groups = cadpeek.query(plan, instances=True, group_by="block_name")["groups"]
    assert {g["block_name"]: g["count"] for g in groups} == {"DOOR": 2, "WINDOW": 1}
    assert cadpeek.query(plan, instances=True, include_blocks=True).get("blocks")


@pytest.mark.parametrize(("kwargs", "want"), [
    ({"types": ["LINE"]}, "query INSERT instances separately from expanded entity types"),
    ({"source": "1F"}, "source conflicts with query filters"),
    ({"include_points": True}, "query instances does not support include_points"),
    ({"include_occluded": True}, "query instances does not support include_occluded"),
    ({"include_points": True, "include_occluded": True},
     "query instances does not support include_points, include_occluded"),
])
def test_query_instances_refuses_what_instances_cannot_use(plan, kwargs, want):
    with pytest.raises(ValueError, match=want):
        cadpeek.query(plan, instances=True, **kwargs)


def test_query_instances_accepts_explicit_defaults_of_entity_only_flags(plan):
    want = cadpeek.query(plan, instances=True)
    assert cadpeek.query(plan, instances=True, include_points=False, include_occluded=False) == want
    assert want["total"] == 3


@pytest.mark.parametrize("instances", [True, False])
def test_query_trims_list_layers_like_the_csv_form(plan, instances):
    # The old instance route joined a list into CSV and the kernel trimmed it; the shared route must too.
    by_csv = cadpeek.query(plan, instances=instances, layers="0")
    assert by_csv["total"] == (3 if instances else 4)
    for layers in ([" 0"], ["0 ", "  "], [" 0 ", "NOPE"]):
        assert cadpeek.query(plan, instances=instances, layers=layers)["total"] == by_csv["total"], layers
    assert cadpeek.query(plan, instances=instances, layers=[" NOPE "])["total"] == 0


def test_render_refusals_match_validate_and_route():
    """The facade copies two `RenderRequest` route-validation texts; a Rust rewording must fail here, not drift.

    Scans the whole `impl RenderRequest` block: `validate_and_route` delegates its checks to helpers
    such as `resolve_route` (#1341), so slicing one function body would miss them."""
    src = Path(__file__).resolve().parents[1] / "rust" / "cadpeek_rs" / "src" / "command_dispatch.rs"
    if not src.is_file():
        pytest.skip("Rust sources are not shipped with this install")
    text = src.read_text(encoding="utf-8")
    start = text.index("impl<'a> RenderRequest<'a> {")
    body = text[start:text.index("\n}\n", start)]
    assert "pub fn validate_and_route(" in body
    for msg in (cadpeek._PLOT_NEEDS_PDF, cadpeek._STB_NEEDS_PLOT):
        assert f'"{msg}"' in body, msg
    # The facade's `.pdf`/`.svg` max_kb refusal copies `refuse_unused_max_kb` (#1643).
    assert '"max_kb only applies to JPEG output; {output} does not use it, so omit max_kb or render a .jpg"' in text
