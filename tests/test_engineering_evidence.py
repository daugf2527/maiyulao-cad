"""Check measurement provenance, native dependencies and staged edit evidence."""
import json
import subprocess

import ezdxf
import pytest
from test_edit_drawing import CLI, ROOT, mcp, run

import cadpeek

PUBLIC = ROOT / "tests/fixtures/public_dwgs"


def submit(route, src, spec, out, reject=None):
    if route == "python":
        if reject:
            with pytest.raises(ValueError, match=reject):
                cadpeek.edit_drawing(src, spec, out)
            return
        return cadpeek.edit_drawing(src, spec, out)
    if route == "mcp":
        response = run("mcp", stdin=json.dumps({
            "jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "cad_annotate", "arguments": {
                "file": str(src), "edit": spec, "out": str(out)}},
        }) + "\n")["result"]
        assert response["isError"] == bool(reject), response
        result = json.loads(response["content"][0]["text"])
    else:
        proc = subprocess.run([CLI, "annotate", src, "--edit", "-", "-o", out, "--json"],
                              input=json.dumps(spec), capture_output=True, text=True, timeout=30)
        assert (proc.returncode != 0) == bool(reject), proc.stdout
        result = json.loads(proc.stdout)
    if reject:
        assert reject in result["message"], result
    else:
        return result


@pytest.mark.parametrize("ext", ["dwg", "dxf"])
@pytest.mark.parametrize("route", ["cli", "python", "mcp"])
@pytest.mark.parametrize("x", [0., 1e9, -1e9])
def test_shifted_origin_preserves_changed_scope(tmp_path, ext, route, x):
    """A representable edit cannot disappear just because the drawing is georeferenced."""
    src, out = tmp_path / f"base.{ext}", tmp_path / f"out.{ext}"
    base = cadpeek.create_drawing({"units": "mm", "entities": [
        {"type": "line", "from": [x, 0], "to": [x + 100, 10]},
        {"type": "circle", "center": [x + 200, 0], "radius": 10}]}, src)
    original = src.read_bytes()
    line, circle = (row["handle_hex"] for row in base["entities"])
    endpoint = [x + 100 + .00001, 10]
    assert endpoint[0] != x + 100
    scope = {"type": "changed_handles", "handles": [line]}
    position = {"type": "position", "handle_hex": line, "point": "end",
                "expected": endpoint, "tolerance": 0}
    radius = {"type": "radius", "handle_hex": circle, "expected": 10, "tolerance": 0}
    spec = {"snapshot_version": base["snapshot_version"],
            "operations": [{"op": "set", "handle_hex": line, "to": endpoint}],
            "assertions": [scope, position, radius]}
    preview = submit(route, src, dict(spec, dry_run=True), out)
    assert not preview["published"] and preview["readback_verified"]
    assert preview["snapshot_version"] is None and preview["out_path"] is None
    assert preview["impact"]["modified"] == [line]
    assert set(tmp_path.iterdir()) == {src}
    for bad in (dict(scope, handles=[]), dict(scope, handles=[line, circle]),
                dict(scope, handles=[line, line]), dict(position, expected=[x + 100, 10]),
                dict(radius, expected=9), dict(radius, tolerance=-1),
                {"type": "length", "handle_hex": line, "expected": 100, "tolerance": 0}):
        submit(route, src, dict(spec, assertions=[bad]), out, reject="assertions")
        assert set(tmp_path.iterdir()) == {src} and src.read_bytes() == original
    actual = submit(route, src, spec, out)
    assert actual["published"] and actual["impact"] == preview["impact"]
    assert actual["impact"]["added"] == actual["impact"]["removed"] == []
    row = actual["impact"]["details"][0]
    assert row["before"]["to"] == [x + 100, 10, 0]
    assert row["after"]["to"] == [*endpoint, 0]
    if ext == "dxf":
        doc = ezdxf.readfile(out)
        assert tuple(doc.entitydb[line].dxf.end) == (*endpoint, 0)
        assert doc.entitydb[circle].dxf.radius == 10
    assert src.read_bytes() == original


def test_mixed_suffixes_are_not_averaged(tmp_path):
    p = tmp_path / "mixed.dxf"
    d = ezdxf.new("R2010", units=0, setup=True)
    m = d.modelspace()
    m.add_lwpolyline([(0, 0), (100, 0), (100, 50), (0, 50)], close=True)
    for n, unit in enumerate(("mm", "m", "mm", "m")):
        dim = m.add_linear_dim(base=(0, -5 - n * 5), p1=(0, 0), p2=(100, 0),
                               override={"dimpost": "<>" + unit, "dimlfac": 1.0})
        dim.render()
    d.saveas(p)
    for measure in (cadpeek.stats_drawing, cadpeek.extract_loops):
        auto = measure(p)
        assert auto["area_m2_unavailable_reason"] == "mixed_dimpost_units"
        assert auto.get("total_net_area_m2") is None
        manual = measure(p, unit="mm")
        assert manual["meters_per_scaled_unit"] == .001
        assert manual["total_net_area_m2"] == pytest.approx(.005)


def test_dimension_display_is_not_a_physical_scale():
    p = PUBLIC / "sample_AC1014.dwg"
    for r in (run("measure", p, "--json"), mcp("cad_measure", file=str(p)),
              cadpeek.stats_drawing(p), cadpeek.extract_loops(p)):
        assert r["total_net_area"] is None
        assert "acis_region_geometry_omitted(1)" in r["degraded_reasons"]
        assert r.get("total_net_area_m2") is None
        assert r["area_m2_confidence"] == "unavailable"
        assert r["area_m2_unavailable_reason"] == "dimension_text_requires_explicit_unit"
        assert all(row.get("area_m2") is None for row in r.get("loops", []))
    r = cadpeek.stats_drawing(p, unit="in", scale=2)
    assert r["total_net_area_m2"] is None
    detail = r["length_basis"]
    assert detail == run("measure", p, "--only", "lengths", "--scale", "2", "--json")["length_basis"]
    assert detail["by_reason"]["projected"]["length"] == pytest.approx(2 * 88.241045)
    assert detail["by_reason"]["multiline"]["length"] == pytest.approx(2 * 127.13482)
    assert sum(x["length"] for x in detail["by_reason"].values()) == pytest.approx(r["total_linear_length"])


def test_real_geometry_dependency(tmp_path):
    p = PUBLIC / "mechanical_example-imperial.dwg"
    r = run("query", p, "--dependencies", "362", "--json")
    assert r == mcp("cad_query", file=str(p), dependencies="362")
    assert r == cadpeek.query_entities(p, dependencies="362")
    assert any(x["kind"] == "reactor" and x["handle_hex"] == "49C" for x in r["outgoing"])
    dep = next(x for x in r["incoming"] if x["handle_hex"] == "49C")
    assert dep["kind"] == "ACDBASSOCGEOMDEPENDENCY" and dep["owner_hex"] == "42B"
    assert dep["read"] and dep["write"]
    spec = {"snapshot_version": r["snapshot_version"], "operations": [
        {"op": "move", "handle_hex": "362", "etype": "CIRCLE", "delta": [1, 0]}]}
    target = tmp_path / "blocked.dwg"
    with pytest.raises((ValueError, RuntimeError), match="49C.*ACDBASSOCGEOMDEPENDENCY"):
        cadpeek.edit_drawing(p, spec, target)
    assert not target.exists()


def test_move_preserves_group_membership(tmp_path):
    p = tmp_path / "group.dxf"
    doc = ezdxf.new("R2010")
    m = doc.modelspace()
    a, b = m.add_circle((0, 0), 5), m.add_circle((20, 0), 5)
    doc.groups.new("pair").set_data([a, b])
    doc.saveas(p)
    h = a.dxf.handle
    spec = {"snapshot_version": cadpeek.query_entities(p)["snapshot_version"], "operations": [
        {"op": "move", "handle_hex": h, "etype": "CIRCLE", "delta": [2, 3]}]}
    out = tmp_path / "moved.dxf"
    cadpeek.edit_drawing(p, spec, out)
    d = ezdxf.readfile(out)
    # ezdxf loads GROUP handles through a set; iteration order is not stable.
    assert sorted(e.dxf.handle for e in d.groups.get("pair")) == sorted([h, b.dxf.handle])
    assert d.entitydb[h].dxf.center == (2, 3, 0)
    assert d.entitydb[h].get_reactors() == a.get_reactors()
    audit = d.audit()
    assert not audit.fixes and not audit.errors
    for action in ("copy", "delete"):
        op = dict(spec["operations"][0], op=action)
        if action == "delete":
            op.pop("delta")
        with pytest.raises(ValueError, match="GROUP"):
            cadpeek.edit_drawing(p, dict(spec, operations=[op]), tmp_path / f"{action}.dxf")


def test_real_lighting_readback_and_rejection(tmp_path):
    p = PUBLIC / "blocks_and_tables_-_metric.dwg"
    before = cadpeek.block_instances(p, layout="Model", block_filter="Lighting fixture")
    lamp = before["instances"][0]
    h = lamp["handle_hex"]
    target = [lamp["x"] + 1, lamp["y"]]
    spec = {"snapshot_version": before["snapshot_version"], "operations": [
        {"op": "move_insert", "block": lamp["raw_block_name"], "handle_hex": h, "delta": [1, 0]}],
        "assertions": [{"type": "changed_handles", "handles": [h]},
                       {"type": "position", "handle_hex": h, "expected": target, "tolerance": 1e-8}]}
    out = tmp_path / "light.dwg"
    preview = mcp("cad_annotate", file=str(p), edit=dict(spec, dry_run=True), out=str(out))
    assert not out.exists() and not preview["published"]
    result = run("annotate", p, "--edit", "-", "-o", out, "--json", stdin=json.dumps(spec))
    assert result["published"] and result["readback_verified"]
    assert preview["impact"] == result["impact"]
    assert result["impact"]["modified"] == [h]
    assert result["impact"]["added"] == result["impact"]["removed"] == []
    assert result["assertions_checked"] == 2
    spec["assertions"][1]["expected"][0] += 1
    failed = tmp_path / "failed.dwg"
    with pytest.raises((ValueError, RuntimeError), match=r"assertions\[1\]"):
        cadpeek.edit_drawing(p, spec, failed)
    assert not failed.exists()


@pytest.mark.parametrize("ext", ["dwg", "dxf"])
def test_parameter_and_exact_scope(tmp_path, ext):
    src, out = tmp_path / f"plate.{ext}", tmp_path / f"long.{ext}"
    result = cadpeek.create_drawing({"units": "mm", "entities": [
        {"type": "line", "id": "edge", "from": [300, 0], "to": [300, 150]},
        {"type": "circle", "id": "hole", "center": [50, 50], "radius": 10},
        {"type": "dimension", "id": "width", "axis": "x", "from": [0, 0], "to": [300, 0], "offset": -30}],
        "operations": [{"op": "bind_parameter", "ref": "width", "parameter": "length",
                        "targets": [{"field": "translate", "of": "edge", "direction": [1, 0]}]}]}, src)
    edge, hole, driver = [x["handle_hex"] for x in result["entities"]]
    links = cadpeek.query_entities(src, dependencies=edge)
    assert any(x.get("driver_hex") == driver and x["parameter"] == "length" and
               x["rule"]["field"] == "translate" for x in links["incoming"])
    assert driver in links["transform_blocker"]
    assert any(x["handle_hex"] == edge for x in cadpeek.query_entities(src, dependencies=driver)["outgoing"])
    spec = {"snapshot_version": links["snapshot_version"], "operations": [
        {"op": "set_parameter", "parameter": "length", "value": 400, "handle_hex": driver}],
        "assertions": [{"type": "changed_handles", "handles": [driver]},
                       {"type": "length", "handle_hex": edge, "expected": 150, "tolerance": 1e-9},
                       {"type": "radius", "handle_hex": hole, "expected": 10, "tolerance": 0}]}
    with pytest.raises(ValueError, match="changed_handles"):
        cadpeek.edit_drawing(src, spec, out)
    assert set(tmp_path.iterdir()) == {src}
    spec["assertions"][0]["handles"].append(edge)
    point = {"type": "position", "handle_hex": edge, "point": "end", "expected": [300, 150], "tolerance": 0}
    spec["assertions"].append(point)
    with pytest.raises(ValueError, match="position"):
        cadpeek.edit_drawing(src, spec, out)
    assert not out.exists()
    point["expected"][0] = 400
    impact = cadpeek.edit_drawing(src, spec, out)["impact"]
    assert set(impact["modified"]) == {driver, edge}
    assert impact["added"] == impact["removed"] == []
    side = next(v for v in impact["details"] if v["handle_hex"] == edge)
    assert side["before"]["from"] == [300, 0, 0] and side["after"]["from"] == [400, 0, 0]


def test_add_delete_and_net_noop(tmp_path):
    p, out = tmp_path / "base.dxf", tmp_path / "final.dxf"
    base = cadpeek.create_drawing({"units": "mm", "entities": [
        {"type": "circle", "center": [5, 3], "radius": 2},
        {"type": "line", "from": [0, 0], "to": [3, 4]}]}, p)
    circle, line = [x["handle_hex"] for x in base["entities"]]
    spec = {"snapshot_version": base["snapshot_version"], "operations": [
        {"op": "set", "handle_hex": line, "to": [5, 6]},
        {"op": "set", "handle_hex": line, "to": [3, 4]},
        {"op": "delete", "etype": "CIRCLE", "handle_hex": circle},
        {"op": "add", "type": "arc", "id": "rim", "center": [0, 0], "radius": 4, "start_deg": 0, "end_deg": 90}],
        "assertions": [{"type": "changed_handles", "handles": [circle, "rim"]},
                       {"type": "length", "handle_hex": "rim", "expected": 6.28318530718, "tolerance": 1e-10}]}
    result = cadpeek.edit_drawing(p, spec, out)
    assert result["impact"]["removed"] == [circle]
    assert result["impact"]["added"] == [result["entities"][0]["handle_hex"]]
    assert result["impact"]["modified"] == []
