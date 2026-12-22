"""Exercise native, version-bound edits across all three public entry points."""
from concurrent.futures import ThreadPoolExecutor
from hashlib import sha256
import json
import os
from pathlib import Path
import subprocess

import ezdxf
import pytest

import cadpeek

ROOT = Path(__file__).resolve().parents[1]
CLI = os.environ.get("CAD_BIN", ROOT / "rust/cadpeek_rs/target/debug/maiyulao-cad")
SAMPLE = ROOT / "examples/apartment.json"


def run(*args, stdin=None):
    process = subprocess.run([CLI, *args], input=stdin, capture_output=True, text=True, timeout=30)
    assert process.returncode == 0, (process.stdout, process.stderr)
    return json.loads(process.stdout)


def mcp(tool, **args):
    mcp_flags = ["--workspace", str(Path(args["out"]).parent)] if "out" in args else []
    response = run("mcp", *mcp_flags, stdin=json.dumps({
        "jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": tool, "arguments": args},
    }) + "\n")["result"]
    assert not response["isError"], response
    return json.loads(response["content"][0]["text"])


def move(item, delta=(300, 0)):
    return {"op": "move_insert", "block": item["raw_block_name"],
            "handle_hex": item["handle_hex"], "delta": list(delta)}


def prepare(tmp_path, ext="dxf"):
    source = tmp_path / f"source.{ext}"
    cadpeek.create_drawing(json.loads(SAMPLE.read_text(encoding="utf-8")), source)
    query = cadpeek.block_instances(source, layout="Model")
    doors = [i for i in query["instances"] if i["raw_block_name"] == "Door900"]
    assert len(doors) == 3 and not any(i["is_dynamic_block"] for i in doors)
    selected, = [d for d in doors if (d["x"], d["y"]) == (3900, 180)]
    return source, query, {"snapshot_version": query["snapshot_version"], "operations": [move(selected)]}


def independent_check(source, target, handle):
    before, after = ezdxf.readfile(source), ezdxf.readfile(target)
    assert before.units == after.units == 4
    assert {b.name for b in before.blocks} == {b.name for b in after.blocks}
    for block in before.blocks:
        other = after.blocks[block.name]
        assert len(block) == len(other)
        for old, new in zip(block, other):
            assert old.dxftype() == new.dxftype()
            expected = old.dxfattribs()
            if old.dxf.handle == handle:
                expected["insert"] = (4200, 180, 0)
            assert new.dxfattribs() == expected
            if old.dxftype() == "LWPOLYLINE":
                assert old.get_points() == new.get_points()
    audit = after.audit()
    assert not audit.errors and not audit.fixes


@pytest.mark.parametrize("ext", ["dwg", "dxf"])
def test_move_one_of_three_same_name_inserts(tmp_path, ext):
    source, before, spec = prepare(tmp_path, ext)
    original = sha256(source.read_bytes()).digest()
    handle = spec["operations"][0]["handle_hex"]
    # CLI, MCP and the Python API return the same query result, with doc_id right after ok.
    for listed in (run("query", source, "--instances", "--layout", "Model", "--json"),
                   mcp("cad_query", file=str(source), instances=True, layout="Model"), before):
        keys = list(listed)
        assert "doc_id" in listed and keys.index("doc_id") == keys.index("ok") + 1
        assert listed["doc_id"] == before["snapshot_version"]
        assert listed == before
    # The Python diff runs the CLI diff command, so both return the same object.
    assert cadpeek.diff_drawings(source, source) == run("diff", source, source, "--json")
    assert "operations" in run("schema", "annotate")["edit_schema"]["required"]
    info = run("inspect", source, "--json")["inspect"]
    assert len(info["dims"]) == 6
    instances = {i["handle_hex"]: i for i in before["instances"]}
    assert len(instances) == 13
    for channel in ("cli", "mcp", "python"):
        target = tmp_path / f"{channel}.{ext}"
        if channel == "cli":
            result = run("annotate", source, "--edit", "-", "-o", target, "--json", stdin=json.dumps(spec))
        elif channel == "mcp":
            result = mcp("cad_annotate", file=str(source), edit=spec, out=str(target))
        else:
            result = cadpeek.edit_drawing(source, spec, target)
        assert result["readback_verified"] and result["input_snapshot_version"] == before["snapshot_version"]
        assert result["scope"] == "model_insert_only" and not result["associations_updated"]
        assert result["changes"] == [{"op": "move_insert", "handle_hex": handle, "block": "Door900",
                                      "from": [3900, 180], "to": [4200, 180]}]
        after = cadpeek.block_instances(target)
        assert after["snapshot_version"] != before["snapshot_version"]
        assert after["units"] == before["units"]
        changed = {i["handle_hex"]: i for i in after["instances"]}
        assert changed.keys() == instances.keys()
        for key, item in instances.items():
            expected = item.copy()
            if key == handle:
                x0, y0, x1, y1 = item["bbox"]
                expected.update(x=4200, bbox=[x0 + 300, y0, x1 + 300, y1])
            assert changed[key] == expected
        check = run("inspect", target, "--json")["inspect"]
        for key in ("entity_types", "layers_counts", "texts", "dims", "layouts"):
            assert check[key] == info[key]
        area = run("measure", target, "--loops", "--layer", "AREA", "--json")
        assert area["area_m2_confidence"] == "verified" and area["total_net_area_m2"] == 72
        if ext == "dxf":
            independent_check(source, target, handle)
        assert sha256(source.read_bytes()).digest() == original


def test_batch_extents_and_stale_version(tmp_path):
    source, before, spec = prepare(tmp_path)
    second = before["instances"][0]
    spec["operations"].append(move(second, (20000, -15000)))
    target = tmp_path / "two.dxf"
    result = cadpeek.edit_drawing(source, spec, target)
    assert len(result["changes"]) == 2
    doc = ezdxf.readfile(target)
    pos = doc.entitydb[second["handle_hex"]].dxf.insert
    assert pos == (second["x"] + 20000, second["y"] - 15000, 0)
    assert doc.header["$EXTMAX"][0] >= pos.x + 1800
    assert doc.header["$EXTMIN"][1] <= pos.y + 30
    with pytest.raises((ValueError, RuntimeError), match="InputChanged"):
        cadpeek.edit_drawing(target, spec, tmp_path / "stale.dxf")
    assert set(tmp_path.iterdir()) == {source, target}


def test_preserve_native_xdata(tmp_path):
    source, _, spec = prepare(tmp_path)
    doc = ezdxf.readfile(source)
    doc.appids.add("EDITTEST")
    handle = spec["operations"][0]["handle_hex"]
    tags = [(1000, "door-id"), (1070, 12)]
    doc.entitydb[handle].set_xdata("EDITTEST", tags)
    doc.saveas(source)
    spec["snapshot_version"] = cadpeek.block_instances(source)["snapshot_version"]
    out = tmp_path / "metadata.dxf"
    cadpeek.edit_drawing(source, spec, out)
    saved = ezdxf.readfile(out).entitydb[handle]
    assert [(t.code, t.value) for t in saved.get_xdata("EDITTEST")] == tags


@pytest.mark.parametrize("sample,block,refusal", [
    ("blocks_and_tables_-_metric.dwg", "Lighting fixture", None),
    ("sample_AC1018.dwg", "my_block_v2", None),
    ("xref_office/new-office-layout-with-xref.dwg", "PLANT", "external references"),
])
def test_public_dwg_publication_gate(tmp_path, sample, block, refusal):
    source = ROOT / "tests" / "fixtures" / "public_dwgs" / sample
    target = tmp_path / "copy.dwg"
    digest = sha256(source.read_bytes()).digest()
    query = cadpeek.block_instances(source, layout="Model", limit=10000)
    selected = next(i for i in query["instances"] if i["raw_block_name"] == block
                    and len(i["insert_handle_path"]) == 1 and not i["is_dynamic_block"]
                    and not i["attribs"] and not i["source_document_id"])
    spec = {"snapshot_version": query["snapshot_version"], "operations": [move(selected, (1, 0))]}
    if refusal:
        with pytest.raises((ValueError, RuntimeError), match=refusal):
            cadpeek.edit_drawing(source, spec, target)
        assert not list(tmp_path.iterdir())
    else:
        assert cadpeek.edit_drawing(source, spec, target)["readback_verified"]
        after = cadpeek.block_instances(target, layout="Model", limit=10000)
        assert after["total"] == query["total"]
        edited, = [i for i in after["instances"] if i["handle_hex"] == selected["handle_hex"]]
        assert edited["x"] == pytest.approx(selected["x"] + 1, rel=0, abs=1e-8)
        assert edited["y"] == selected["y"]
    assert sha256(source.read_bytes()).digest() == digest


def test_failed_batch_never_publishes(tmp_path):
    source, before, spec = prepare(tmp_path)
    original = source.read_bytes()
    existing = tmp_path / "existing.dxf"
    existing.write_bytes(b"keep")
    bad_output = tmp_path / "failed.dxf"
    second = move(before["instances"][0])
    line = ezdxf.readfile(source).modelspace().query("LINE")[0]
    for invalid in (spec["operations"][0], dict(second, block="wrong"),
                    dict(second, handle_hex=line.dxf.handle), dict(second, handle_hex="not-hex"),
                    dict(second, handle_hex="0"), dict(second, delta=[0, 0]),
                    dict(second, handle_hex="FFFFFFFFFFFF"), dict(second, delta=[1e-40, 0]),
                    dict(second, op="delete"), dict(second, extra=True)):
        batch = dict(spec, operations=spec["operations"] + [invalid])
        with pytest.raises(ValueError, match="InvalidArgs"):
            cadpeek.edit_drawing(source, batch, bad_output)
        assert not bad_output.exists()
    for target in (source, existing, tmp_path / "wrong.dwg"):
        with pytest.raises(ValueError, match="InvalidArgs"):
            cadpeek.edit_drawing(source, spec, target)
    assert source.read_bytes() == original and existing.read_bytes() == b"keep"
    assert set(tmp_path.iterdir()) == {source, existing}


def test_concurrent_edits_only_publish_once(tmp_path):
    source, _, spec = prepare(tmp_path)
    target = tmp_path / "edited.dxf"

    def write(dx):
        op = dict(spec["operations"][0], delta=[dx, 0])
        try:
            cadpeek.edit_drawing(source, dict(spec, operations=[op]), target)
            return dx
        except (ValueError, RuntimeError) as exc:
            assert "exists" in str(exc).lower()
            return None

    with ThreadPoolExecutor(max_workers=4) as pool:
        winners = [v for v in pool.map(write, range(1, 9)) if v]
    after = ezdxf.readfile(target).entitydb[spec["operations"][0]["handle_hex"]]
    assert winners == [after.dxf.insert.x - 3900]
    assert set(tmp_path.iterdir()) == {source, target}


@pytest.mark.parametrize("restriction", ["locked", "array", "attributes", "nested"])
def test_unsupported_targets(tmp_path, restriction):
    source, _, spec = prepare(tmp_path)
    doc = ezdxf.readfile(source)
    door = doc.entitydb[spec["operations"][0]["handle_hex"]]
    if restriction == "locked":
        doc.layers.get(door.dxf.layer).lock()
    elif restriction == "array":
        door.dxf.column_count = 2
        door.dxf.column_spacing = 3000
    elif restriction == "attributes":
        door.add_attrib("ID", "D1", door.dxf.insert)
    else:
        nested = doc.blocks["Chair"].add_blockref("Door900", (1, 1))
        spec["operations"][0]["handle_hex"] = nested.dxf.handle
    doc.saveas(source)
    spec["snapshot_version"] = cadpeek.block_instances(source)["snapshot_version"]
    with pytest.raises(ValueError, match=r"operations\[0\]"):
        cadpeek.edit_drawing(source, spec, tmp_path / "invalid.dxf")
    assert list(tmp_path.iterdir()) == [source]
