"""Evidence shared by the four verification jobs. Each test belongs to one job."""
from collections import Counter
import json
import math
import subprocess

import pytest

import common


def test_hostile_processes():
    import libprobes

    rows = libprobes.p_crafted()
    assert libprobes.validate_crafted(rows) == 0


def _cli(verb, path, *args, layout="Model"):
    output = subprocess.check_output(
        [common.cad_bin(), verb, path, "--layout", layout, *args, "--json"], timeout=90, text=True
    )
    value = json.loads(output)
    assert common.valid_payload(verb, value)
    return value


def _mcp(verb, path, **options):
    from pathlib import Path

    target = Path(path).resolve()
    args = {"layout": "Model", **options}
    code = f"return cad.{verb}({json.dumps(target.name)}, {json.dumps(args)});"
    request = {"jsonrpc": "2.0", "id": 1, "method": "tools/call",
               "params": {"name": "cad_eval", "arguments": {"code": code}}}
    reply = json.loads(subprocess.check_output(
        [common.cad_bin(), "mcp", "--workspace", str(target.parent)],
        input=json.dumps(request) + "\n", text=True, timeout=30
    ))
    assert reply["id"] == 1 and reply["result"]["isError"] is False, reply
    return json.loads(reply["result"]["content"][0]["text"])["result"]


@pytest.mark.parametrize("missing", [False, True], ids=["complete", "missing-xref"])
def test_three_interfaces(tmp_path, missing):
    import cadpeek
    import ezdxf

    path = tmp_path / "drawing.dxf"
    doc = ezdxf.new("R2010")
    model = doc.modelspace()
    model.add_lwpolyline([(0, 0), (20, 0), (20, 10), (0, 10)], close=True)
    for y in range(4):
        model.add_text(f"T{y}", dxfattribs={"insert": (1, y), "height": 0.2})
    if missing:
        doc.add_xref_def(filename="missing.dxf", name="REF")
        model.add_blockref("REF", (0, 0))
    doc.saveas(path)

    measurements = [_cli("measure", path), _mcp("measure", path), cadpeek.measure(path, layout="Model")]
    for result in measurements:
        assert result["ok"] is True and result["active_layout"] == "Model"
        assert result["degraded"] is missing
        assert result["area_certainty"] == ("partial" if missing else "exact")
        assert result["total_net_area"] == (None if missing else 200)
        assert result["total_gross_area"] == (None if missing else 200)
        assert any("missing_xrefs" in r for r in result["degraded_reasons"]) is missing
        if missing:
            assert result["by_layer"] and all(row["closed_area"] is None for row in result["by_layer"])

    for offset in (0, 2):
        pages = [
            _cli("query", path, "--type", "ANY_TEXT", "--limit", "2", "--offset", str(offset)),
            _mcp("query", path, types=["ANY_TEXT"], limit=2, offset=offset),
            cadpeek.query(path, layout="Model", types=["ANY_TEXT"], limit=2, offset=offset),
        ]
        for page in pages:
            assert page["ok"] is True
            assert (page["offset"], page["returned"], page["total"]) == (offset, 2, 4)
            assert page["truncated"] is (offset == 0)
            assert page.get("next_offset") == (2 if offset == 0 else None)
            assert [row["text"] for row in page["entities"]] == [f"T{3-offset}", f"T{2-offset}"]
        assert pages[0]["snapshot_version"] == pages[1]["snapshot_version"]


@pytest.mark.parametrize("loops", [False, True], ids=["stats", "loops"])
def test_native_blocks_scope_duplicate_counts(tmp_path, loops):
    import cadpeek
    import ezdxf

    doc = ezdxf.new("R2010", units=4)
    doc.blocks.new("MARK").add_circle((0, 0), 1)
    for x in (100, 100, 500):
        doc.modelspace().add_blockref("MARK", (x, 200))
    path = tmp_path / "marks.dxf"
    doc.saveas(path)
    for bbox, expected in [(None, 1), ((480, 180, 520, 220), 0)]:
        flags = ["--loops"] if loops else []
        opts = {"loops": loops}
        if bbox:
            flags.extend(["--bbox", ",".join(map(str, bbox))])
            opts["bbox"] = bbox
        for result in (
            _cli("measure", path, *flags),
            _mcp("measure", path, **opts),
            cadpeek.measure(path, layout="Model", **opts),
        ):
            assert result["overlapping_block_duplicates_count"] == expected
            assert "dynamic_bom_variants" not in result


def test_native_blocks_match_across_interfaces(tmp_path):
    from pathlib import Path
    import shutil

    import cadpeek

    path = tmp_path / "title.dwg"
    shutil.copyfile(Path(__file__).parent / "fixtures/public_dwgs/title_block-iso.dwg", path)
    for loops in (False, True):
        flags = ["--loops"] if loops else []
        variants = _cli("measure", path, *flags)["dynamic_bom_variants"]
        assert variants
        assert _mcp("measure", path, loops=loops)["dynamic_bom_variants"] == variants
        assert cadpeek.measure(path, layout="Model", loops=loops)["dynamic_bom_variants"] == variants

    blocks = _cli("query", path, "--instances")["dynamic_blocks"]
    assert blocks
    assert _mcp("query", path, instances=True)["dynamic_blocks"] == blocks
    assert cadpeek.query(path, layout="Model", instances=True)["dynamic_blocks"] == blocks
    assert "dynamic_blocks" not in _mcp("query", path, limit=1)


def _eval_all_instances(path, **options):
    """`measure` with layout=all + instances through cad_eval: MCP subprocess, then PyO3."""
    from pathlib import Path

    import cadpeek

    target = Path(path).resolve()
    args = {"layout": "all", "instances": True, **options}
    code = f"return cad.measure({json.dumps(target.name)}, {json.dumps(args)});"
    return (
        _mcp("measure", path, **args),
        cadpeek.cad_eval(code, workspace=str(target.parent))["result"],
    )


def test_native_blocks_all_layout_instances_match_cli(tmp_path):
    from pathlib import Path
    import shutil

    import ezdxf

    # Dynamic block variants: CLI is the reference for cad_eval (MCP) and Python.
    title = tmp_path / "title.dwg"
    shutil.copyfile(Path(__file__).parent / "fixtures/public_dwgs/title_block-iso.dwg", title)
    cli = _cli("measure", title, "--instances", layout="all")
    assert cli["multi_layout"] is True and cli["dynamic_bom_variants"]
    for result in _eval_all_instances(title):
        assert result["multi_layout"] is True
        assert result["dynamic_bom_variants"] == cli["dynamic_bom_variants"]
        assert result["overlapping_block_duplicates_count"] == cli["overlapping_block_duplicates_count"]
        assert result["instances"] == cli["instances"]
        assert (result["total"], result["returned"]) == (cli["total"], cli["returned"])

    # Overlapping duplicates count the stacked copies among the listed placements, as in the
    # CLI: a bbox that keeps one copy of the pair reports none; no variants are invented.
    doc = ezdxf.new("R2010", units=4)
    doc.blocks.new("MARK").add_circle((0, 0), 1)
    for x in (100, 100, 500):
        doc.modelspace().add_blockref("MARK", (x, 200))
    marks = tmp_path / "marks.dxf"
    doc.saveas(marks)
    for bbox, total, duplicates in [(None, 3, 1), ((480, 180, 520, 220), 1, 0), ((80, 180, 120, 220), 2, 1)]:
        flags = ["--bbox", ",".join(map(str, bbox))] if bbox else []
        opts = {"bbox": list(bbox)} if bbox else {}
        cli = _cli("measure", marks, "--instances", *flags, layout="all")
        for result in (cli, *_eval_all_instances(marks, **opts)):
            assert result["total"] == total
            assert result["overlapping_block_duplicates_count"] == duplicates
            assert "dynamic_bom_variants" not in result


def _eval_all(verb, path, **options):
    """`verb` with layout=all through cad_eval: MCP subprocess, then PyO3."""
    from pathlib import Path

    import cadpeek

    target = Path(path).resolve()
    args = {"layout": "all", **options}
    code = f"return cad.{verb}({json.dumps(target.name)}, {json.dumps(args)});"
    return (
        _mcp(verb, path, **args),
        cadpeek.cad_eval(code, workspace=str(target.parent))["result"],
    )


def _marks_dxf(tmp_path):
    import ezdxf

    doc = ezdxf.new("R2010", units=4)
    doc.blocks.new("MARK").add_circle((0, 0), 1)
    for x in (100, 100, 500):
        doc.modelspace().add_blockref("MARK", (x, 200))
    path = tmp_path / "marks.dxf"
    doc.saveas(path)
    return path


def test_all_layout_query_instances_match_cli(tmp_path):
    from pathlib import Path
    import shutil

    title = tmp_path / "title.dwg"
    shutil.copyfile(Path(__file__).parent / "fixtures/public_dwgs/title_block-iso.dwg", title)
    marks = _marks_dxf(tmp_path)
    for path in (title, marks):
        cli = _cli("query", path, "--instances", layout="all")
        for result in _eval_all("query", path, instances=True):
            assert result["instances"] == cli["instances"]
            assert (result["total"], result["returned"]) == (cli["total"], cli["returned"])
            assert result.get("dynamic_blocks") == cli.get("dynamic_blocks")
            assert result["snapshot_version"] == cli["snapshot_version"]
    # The title block has dynamic definitions; plain MARK inserts invent none.
    assert _cli("query", title, "--instances", layout="all")["dynamic_blocks"]
    assert "dynamic_blocks" not in _cli("query", marks, "--instances", layout="all")


@pytest.mark.parametrize("loops", [False, True], ids=["stats", "loops"])
def test_all_layout_measure_native_blocks_match_cli(tmp_path, loops):
    from pathlib import Path
    import shutil

    title = tmp_path / "title.dwg"
    shutil.copyfile(Path(__file__).parent / "fixtures/public_dwgs/title_block-iso.dwg", title)
    flags = ["--loops"] if loops else []
    cli = _cli("measure", title, *flags, layout="all")
    assert cli["multi_layout"] is True and cli["dynamic_bom_variants"]
    for result in _eval_all("measure", title, loops=loops):
        assert result["multi_layout"] is True
        assert result["dynamic_bom_variants"] == cli["dynamic_bom_variants"]
        assert result["overlapping_block_duplicates_count"] == cli["overlapping_block_duplicates_count"]
        assert result["layout_count"] == cli["layout_count"]
        assert len(result["layouts_data"]) == len(cli["layouts_data"])

    # Aggregate native counts cover the placements every layout's region counts, each physical
    # placement once: a bbox keeping one copy of the stacked pair reports no duplicate.
    marks = _marks_dxf(tmp_path)
    for bbox, duplicates in [(None, 1), ((480, 180, 520, 220), 0)]:
        flags_b = [*flags, "--bbox", ",".join(map(str, bbox))] if bbox else flags
        opts = {"bbox": list(bbox)} if bbox else {}
        cli = _cli("measure", marks, *flags_b, layout="all")
        for result in (cli, *_eval_all("measure", marks, loops=loops, **opts)):
            assert result["overlapping_block_duplicates_count"] == duplicates
            assert "dynamic_bom_variants" not in result


def test_source_identity_three_interfaces(tmp_path):
    import cadpeek
    import ezdxf

    host = ezdxf.new("R2010")
    host.modelspace().add_point((0, 0))
    for name in ("A", "B"):
        child = ezdxf.new("R2010")
        child.modelspace().add_point((0, 0))
        child.saveas(tmp_path / f"{name}.dxf")
        host.add_xref_def(filename=f"{name}.dxf", name=name)
    for name in ("B", "A", "B"):
        host.modelspace().add_blockref(name, (0, 0))
    path = tmp_path / "root.dxf"
    host.saveas(path)

    results = [
        _cli("query", path, "--type", "POINT"),
        _mcp("query", path, types=["POINT"]),
        cadpeek.query(path, layout="Model", types=["POINT"]),
    ]
    def identity(row):
        return row["source_document_id"], row["handle"], tuple(row.get("insert_handle_path", ()))

    expected = sorted(map(identity, results[0]["entities"]))
    assert len(expected) == len(set(expected)) == 4
    assert len({handle for _, handle, _ in expected}) == 1
    assert [doc for doc, _, _ in expected] == [0, 1, 2, 2]
    for result in results:
        rows = result["entities"]
        assert sorted(map(identity, rows)) == expected
        assert str(tmp_path) not in json.dumps(rows)
        for row in rows:
            block = (row.get("block_path") or [None])[-1]
            assert row["source_document_id"] == {None: 0, "A": 1, "B": 2}[block]


@pytest.mark.parametrize("drawing", sorted(common.PUBLIC_DIR.rglob("*.dwg")), ids=lambda p: p.name)
def test_conservation(drawing):
    m = _cli("measure", drawing, "--no-rotate")
    loops = _cli("measure", drawing, "--no-rotate", "--loops", "--no-vertices")
    audit = _cli("audit", drawing, "--no-rotate")
    for field in ("total_gross_area", "total_net_area"):
        area = common.quantity(m, field)
        for value in (common.quantity(loops, field), common.quantity(audit, field + "_cad")):
            assert value == pytest.approx(area, rel=1e-4, abs=1e-8)
    layers = m["by_layer"]
    assert sum(row["entity_count"] for row in layers) == m["total_visible_entities"]
    length = math.fsum(common.quantity(row, "total_length") for row in layers)
    assert length == pytest.approx(common.quantity(m, "total_linear_length"), rel=1e-8, abs=1e-8)


def test_paper_length_conservation(tmp_path):
    import ezdxf

    doc = ezdxf.new("R2010", setup=True)
    paper = doc.layout()
    doc.modelspace().add_line((0, 0), (8, 0))
    paper.add_viewport(center=(60, 60), size=(20, 20), view_center_point=(4, 0), view_height=10)
    paper.add_line((0, 0), (3, 4))
    paper.add_solid([(0, 0), (10, 0), (0, 10), (10, 10)])
    paper.add_linear_dim(base=(0, 5), p1=(0, 0), p2=(5, 0)).render()
    paper.add_line((0, 0), (0, 7), dxfattribs={"layer": "Defpoints"})
    path = tmp_path / "sheet.dxf"
    doc.saveas(path)
    for args, expected in [
        ([], 5), (["--scale", "2"], 10), (["--include-nonplot-layers"], 12),
        (["--layer", "Defpoints"], 7), (["--bbox", "0,0,3,2"], 2.5),
    ]:
        result = json.loads(subprocess.check_output(
            [common.cad_bin(), "measure", path, "--layout", paper.name, *args, "--json"], timeout=30
        ))
        assert result["ok"] and result["paper"]["total_linear_length"] == pytest.approx(expected)
        assert result["total_linear_length"] == pytest.approx(expected)
        assert math.fsum(row["total_length"] for row in result["by_layer"]) == pytest.approx(expected)


@pytest.mark.parametrize("version", ["R2010", "R2013"])
def test_solid_projection(tmp_path, version):
    import ezdxf
    import shapely
    from ezdxf.acis import api
    from ezdxf.render import forms

    doc = ezdxf.new(version)
    solid = doc.modelspace().add_3dsolid()
    mesh = forms.cube(center=False).scale(3, 4, 5).translate(11, 17, 2)
    api.export_dxf(solid, [api.body_from_mesh(mesh)])
    path = tmp_path / "box.dxf"
    doc.saveas(path)
    rows = _cli("query", path, "--type", "3DSOLID", "--include-points", "--no-rotate")
    # Twelve spatial edges, four vertical, two copies of the same XY rectangle.
    assert rows["total"] == 12
    assert Counter(e["length"] for e in rows["entities"]) == {0: 4, 3: 4, 4: 4}
    edges = [shapely.LineString(e["points"]) for e in rows["entities"] if e["length"]]
    assert shapely.union_all(edges).equals(shapely.box(11, 17, 14, 21).boundary)
    assert _cli("measure", path, "--no-rotate")["total_linear_length"] == pytest.approx(28)


def test_solid_instances(tmp_path):
    import ezdxf
    from ezdxf.acis import api
    from ezdxf.render import forms

    doc = ezdxf.new("R2013")
    solid = doc.blocks.new("BOX").add_3dsolid()
    api.export_dxf(solid, [api.body_from_mesh(forms.cube(center=False).scale(3, 4, 5))])
    for _ in range(2):
        doc.modelspace().add_blockref("BOX", (10, 20), dxfattribs={
            "xscale": -2, "yscale": 3, "rotation": 90,
        })
    path = tmp_path / "instances.dxf"
    doc.saveas(path)
    rows = _cli("query", path, "--type", "3DSOLID", "--no-rotate")["entities"]
    assert len(rows) == 24
    assert sorted(Counter(tuple(row["insert_handle_path"]) for row in rows).values()) == [12, 12]
    assert _cli("measure", path)["total_linear_length"] == pytest.approx(2 * 4 * (6 + 12))


def test_upstream_dwg(tmp_path):
    import os
    import projection_overlap
    from pathlib import Path

    directory = Path(os.environ.get("CAD_LENGTH_TRACE", tmp_path))

    result = subprocess.run(
        ["cargo", "test", "--locked", "--manifest-path", "rust/cadpeek_rs/Cargo.toml",
         "--no-default-features", "--features", "cli", "--test", "raw_reference"],
        env=dict(os.environ, CAD_BIN=common.cad_bin(), CAD_LENGTH_TRACE=str(directory)), cwd=common.REPO,
        text=True, capture_output=True, timeout=900,
    )
    assert result.returncode == 0, result.stderr[-2000:] + result.stdout[-1000:]
    assert "plottable_lines_from_original_dwg ... ok" in result.stdout
    assert "trace_model_lengths ... ok" in result.stdout
    assert "cylinder_projection ... ok" in result.stdout
    assert "public_source_instances ... ok" in result.stdout
    assert "nested_xref_instances ... ok" in result.stdout
    assert "query_document_provenance ... ok" in result.stdout
    for stem in ("sample_AC1018", "canteen"):
        projection_overlap.report(directory, stem)


def test_projection_overlap():
    from projection_overlap import summarize

    def row(x1, x2, path):
        return dict(ir_type="3DSOLID", handle="A", instance=path, closed=False,
                    points=[[x1, 0], [x2, 0]], contribution={"length": abs(x2 - x1)})

    stats = summarize([row(0, 4, ["B"]), row(6, 2, ["B"]), row(3, 8, ["C"])])
    assert stats["length"] == 13
    assert stats["union_xy"] == 8
    assert stats["within_instance"] == 2
    assert stats["between_instances"] == 3
    arc = dict(row(0, 2, []), analytic_conic=True, contribution={"length": math.pi})
    sampled = summarize([arc])
    assert sampled["length"] == math.pi and sampled["chord_length"] == 2
    assert sampled["within_instance"] == 0
    instance, = sampled["instances"]
    assert instance["length"] == math.pi and instance["chord_length"] == 2
    assert instance["overlap_xy"] == 0


def test_raw_geometry(tmp_path):
    import ezdxf
    shapely = pytest.importorskip("shapely", minversion="2.0")
    import t5_oracle

    path = tmp_path / "overlap.dxf"
    doc = ezdxf.new("R2010")
    for bounds in [(0, 0, 10, 10), (2, 2, 8, 8), (4, 4, 6, 6), (9, 0, 11, 10)]:
        doc.modelspace().add_lwpolyline(list(shapely.box(*bounds).exterior.coords)[:-1], close=True)
    doc.saveas(path)

    raw = ezdxf.readfile(path)
    upstream = Counter(e.dxf.handle for e in raw.modelspace())
    assert len(upstream) == 4
    query = _cli("query", path, "--type", "LWPOLYLINE")
    assert Counter(row["handle_hex"] for row in query["entities"]) == upstream
    paths = list(t5_oracle.visible_paths(raw, strict=True))
    _, gross = t5_oracle.extract_linework_faces(raw, paths=paths)
    net = t5_oracle.closed_net(paths)
    assert gross == pytest.approx(110)
    assert net == pytest.approx(110 - 36 + 4)
    m = _cli("measure", path)
    assert common.quantity(m, "total_net_area") == pytest.approx(net, rel=1e-6)
    assert common.quantity(m, "total_gross_area") == pytest.approx(gross, rel=1e-6)
    assert common.quantity(m, "total_linear_length") == pytest.approx(math.fsum(p.length for p in paths))


def test_public_annotations():
    import t4_titleblock_eval as labels

    records = [json.loads(line) for line in labels.GT_PATH.read_text(encoding="utf-8").splitlines() if line.strip()]
    public = [r for r in records if r["kind"] == "public_file"]
    assert len(public) == len({r["id"] for r in public}) == 6
    assert any(r["drawing_title"] for r in public)
    for record in public:
        title, _ = labels._run_inspect_tb(common.cad_bin(), common.REPO / record["path"])
        for key in labels.STRUCT_FIELDS:
            assert labels._norm((title or {}).get(key)) == labels._norm(record[key]), (record["id"], key)
