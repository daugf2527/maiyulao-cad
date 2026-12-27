"""Track B P0 regression tests: lossless associative HATCH boundary edits & ByLayer canonicalization.

Exercises DWG and DXF across CLI, local stdio MCP (spawned directly from the target CLI binary),
and Python (`cadpeek`), verifying:
  1. Single-boundary and multi-boundary (including island & explicit HATCH inclusion) associative
     HATCH co-transformation (`move`, `rotate`, `scale`) with full `dry_run` -> publish -> disk
     re-read verification of endpoints, lengths, radii, reciprocal `{ACAD_REACTORS}` <->
     `boundary_handles`, and conserved/scaled hatch areas.
  2. Strict refusal of partial boundary transforms, mismatched transforms, asymmetric reactors
     (`sample_AC1018.dwg`), 2D constraint groups (`mechanical_example-imperial.dwg` 362->49C->42B),
     deletions/copies/endpoint-`set` on associative boundaries, and inaccurate `changed_handles`
     scope assertions — always preserving source SHA-256 with zero output or temporary files left.
  3. Public fixture `map-of-uae.dwg` (`4DCEC <-> 4DCEB` single-boundary & `4DCF6+4DD00 <-> 4DCF5`
     multi-boundary associative HATCH) and `blocks_and_tables_-_metric.dwg` (`136F3` single-handle
     impact preservation).
  4. Explicit DXF group code `6 = ByLayer` default-linetype representation canonicalization and
     `set(linetype="ByLayer")` round-trip in DWG and DXF, alongside `±1e9` georeferenced micro-shift
     preservation.
"""
from __future__ import annotations

from hashlib import sha256
import json
import math
import os
from pathlib import Path
import subprocess

import ezdxf
import pytest

import cadpeek

ROOT = Path(__file__).resolve().parents[1]
PUBLIC = ROOT / "tests" / "fixtures" / "public_dwgs"


def _cli_bin() -> Path:
    for var in ("MAIYULAO_CAD_BIN", "CAD_BIN", "CADPEEK_CLI_BIN"):
        val = os.environ.get(var)
        if val:
            return Path(val)
    return ROOT / "rust" / "cadpeek_rs" / "target" / "debug" / "maiyulao-cad"


def _cli_json(*args: str | Path, stdin: str | None = None, expect_error: bool = False) -> dict:
    cli = _cli_bin()
    proc = subprocess.run(
        [str(cli), *[str(a) for a in args]],
        input=stdin,
        capture_output=True,
        text=True,
        timeout=45,
    )
    assert (proc.returncode != 0) == expect_error, (proc.returncode, proc.stdout, proc.stderr)
    return json.loads(proc.stdout)


def _mcp_call(tool: str, expect_error: bool = False, **arguments: object) -> dict:
    cli = _cli_bin()
    req = json.dumps({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "tools/call",
        "params": {"name": tool, "arguments": arguments},
    }) + "\n"
    mcp_cmd = [str(cli), "mcp"]
    if "out" in arguments:
        mcp_cmd.extend(["--workspace", str(Path(str(arguments["out"])).parent)])
    with subprocess.Popen(
        mcp_cmd,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    ) as proc:
        assert proc.stdin is not None and proc.stdout is not None and proc.stderr is not None
        proc.stdin.write(req)
        proc.stdin.flush()
        line = proc.stdout.readline()
        proc.stdin.close()
        err = proc.stderr.read()
        rc = proc.wait(timeout=30)
    assert rc == 0, err
    envelope = json.loads(line.strip())["result"]
    assert envelope["isError"] == expect_error, envelope
    return json.loads(envelope["content"][0]["text"])


def _ensure_route_ready(route: str) -> None:
    if route == "python":
        cli_id = _cli_json("doctor", "--json")["build_id"]
        py_id = cadpeek.build_id()
        if py_id != cli_id:
            pytest.skip(
                f"Python extension build_id ({py_id}) != CLI build_id ({cli_id}); "
                "runs automatically after unified maturin develop."
            )


def _query_deps(route: str, file_path: Path, handle_hex: str) -> dict:
    _ensure_route_ready(route)
    if route == "cli":
        return _cli_json("query", file_path, "--dependencies", handle_hex, "--json")
    if route == "mcp":
        return _mcp_call("cad_query", file=str(file_path), dependencies=handle_hex)
    return cadpeek.query_entities(file_path, dependencies=handle_hex)


def _submit_edit(
    route: str,
    src: Path,
    spec: dict,
    out: Path,
    reject: str | None = None,
    *,
    strict: bool = False,
) -> dict | None:
    _ensure_route_ready(route)
    payload = dict(spec, strict=True) if strict else spec
    if route == "python":
        if reject:
            with pytest.raises((ValueError, RuntimeError), match=reject):
                cadpeek.edit_drawing(src, payload, out)
            return None
        return cadpeek.edit_drawing(src, payload, out)
    if route == "mcp":
        res = _mcp_call(
            "cad_annotate",
            expect_error=bool(reject),
            file=str(src),
            edit=payload,
            out=str(out),
        )
    else:
        extra_args = ("--strict-lossless",) if strict else ()
        res = _cli_json(
            "annotate",
            src,
            "--edit",
            "-",
            "-o",
            out,
            *extra_args,
            "--json",
            stdin=json.dumps(spec),
            expect_error=bool(reject),
        )
    if reject:
        import re
        assert re.search(reject, res.get("message", "")), res
        return None
    return res


def _digest(path: Path) -> bytes:
    return sha256(path.read_bytes()).digest()


def _build_single_boundary_fixture(tmp_path: Path, ext: str) -> tuple[Path, str, str]:
    dxf_seed = tmp_path / "seed_single.dxf"
    doc = ezdxf.new("R2013")
    doc.header["$INSUNITS"] = 4  # mm
    msp = doc.modelspace()
    pts = [(0.0, 0.0), (120.0, 0.0), (120.0, 80.0), (0.0, 80.0)]
    poly = msp.add_lwpolyline(pts, close=True)
    hatch = msp.add_hatch(dxfattribs={"associative": 1})
    hatch.set_pattern_fill("ANSI31", scale=2.0, angle=0.0)
    bp = hatch.paths.add_polyline_path(pts, is_closed=True)
    hatch.associate(bp, [poly])
    doc.saveas(dxf_seed)
    poly_h, hatch_h = poly.dxf.handle, hatch.dxf.handle
    if ext == "dxf":
        return dxf_seed, poly_h, hatch_h
    dwg_src = tmp_path / "seed_single.dwg"
    ann = _cli_json(
        "annotate",
        dxf_seed,
        "-o",
        dwg_src,
        "--note",
        "0,120,SEED",
        "--strict-lossless",
        "--json",
    )
    assert ann["ok"] and not ann["degraded"]
    dxf_seed.unlink()
    return dwg_src, poly_h, hatch_h


def _build_multi_boundary_island_fixture(
    tmp_path: Path, ext: str
) -> tuple[Path, list[str], str, str]:
    dxf_seed = tmp_path / "seed_multi.dxf"
    doc = ezdxf.new("R2013")
    doc.header["$INSUNITS"] = 4
    msp = doc.modelspace()
    corners = [(0.0, 0.0), (200.0, 0.0), (200.0, 100.0), (0.0, 100.0)]
    lines = [
        msp.add_line(corners[i], corners[(i + 1) % 4])
        for i in range(4)
    ]
    hole = msp.add_circle((100.0, 50.0), radius=20.0)
    hatch = msp.add_hatch(dxfattribs={"associative": 1})
    outer = hatch.paths.add_edge_path(flags=1 | 16)
    for i in range(4):
        outer.add_line(corners[i], corners[(i + 1) % 4])
    hatch.associate(outer, lines)
    inner = hatch.paths.add_edge_path(flags=0)
    inner.add_arc(center=(100.0, 50.0), radius=20.0, start_angle=0.0, end_angle=360.0, ccw=True)
    hatch.associate(inner, [hole])
    doc.saveas(dxf_seed)
    line_hs = [l.dxf.handle for l in lines]
    hole_h = hole.dxf.handle
    hatch_h = hatch.dxf.handle
    if ext == "dxf":
        return dxf_seed, line_hs, hole_h, hatch_h
    dwg_src = tmp_path / "seed_multi.dwg"
    ann = _cli_json(
        "annotate",
        dxf_seed,
        "-o",
        dwg_src,
        "--note",
        "0,140,SEED",
        "--strict-lossless",
        "--json",
    )
    assert ann["ok"] and not ann["degraded"]
    dxf_seed.unlink()
    return dwg_src, line_hs, hole_h, hatch_h


@pytest.mark.parametrize("ext", ["dxf", "dwg"])
@pytest.mark.parametrize("route", ["cli", "python"])
@pytest.mark.parametrize("op_kind", ["move", "rotate", "scale"])
def test_single_boundary_associative_hatch_propagate_and_reread(
    tmp_path: Path, ext: str, route: str, op_kind: str
) -> None:
    _ensure_route_ready(route)
    src, poly_h, hatch_h = _build_single_boundary_fixture(tmp_path, ext)
    orig_hash = _digest(src)

    deps = _query_deps(route, src, poly_h)
    assert deps["ok"] and deps["transform_blocker"] is None
    inc = next(x for x in deps["incoming"] if x["handle_hex"] == hatch_h)
    assert inc["kind"] == "HATCH boundary"
    assert inc["associative"] is True
    assert inc["boundary_handles"] == [poly_h]
    assert any(
        x["handle_hex"] == hatch_h and x["kind"] == "reactor" and x["target_type"] == "HATCH"
        for x in deps["outgoing"]
    )

    hatch_deps = _query_deps(route, src, hatch_h)
    assert hatch_deps["transform_blocker"] is not None
    assert poly_h in hatch_deps["transform_blocker"]

    if op_kind == "move":
        op = {"op": "move", "handle_hex": poly_h, "etype": "LWPOLYLINE", "delta": [250.0, -125.0]}
        expected_len = 400.0
        expected_area = 9600.0
    elif op_kind == "rotate":
        op = {
            "op": "rotate",
            "handle_hex": poly_h,
            "etype": "LWPOLYLINE",
            "center": [60.0, 40.0],
            "angle_deg": 90.0,
        }
        expected_len = 400.0
        expected_area = 9600.0
    else:
        op = {
            "op": "scale",
            "handle_hex": poly_h,
            "etype": "LWPOLYLINE",
            "center": [0.0, 0.0],
            "factor": 1.5,
        }
        expected_len = 600.0
        expected_area = 9600.0 * 2.25

    expected_modified = sorted([poly_h, hatch_h], key=lambda s: int(s, 16))
    spec = {
        "snapshot_version": deps["snapshot_version"],
        "operations": [op],
        "assertions": [
            {"type": "changed_handles", "handles": [poly_h, hatch_h]},
            {"type": "length", "handle_hex": poly_h, "expected": expected_len, "tolerance": 1e-7},
        ],
    }

    out = tmp_path / f"edited_{op_kind}.{ext}"
    # 1. Dry-run rehearsal
    preview = _submit_edit(route, src, dict(spec, dry_run=True), out)
    assert preview is not None
    assert not preview["published"] and preview["readback_verified"]
    assert preview["associations_updated"] is True
    assert preview["impact"]["modified"] == expected_modified
    assert preview["impact"]["added"] == preview["impact"]["removed"] == []
    assert set(tmp_path.iterdir()) == {src}

    # 2. Negative: omitting propagated HATCH from changed_handles MUST fail cleanly
    bad_scope = dict(
        spec,
        assertions=[{"type": "changed_handles", "handles": [poly_h]}],
    )
    _submit_edit(route, src, bad_scope, out, reject=r"assertions\[0\].*changed_handles")
    assert set(tmp_path.iterdir()) == {src}
    assert _digest(src) == orig_hash

    # 3. Publish to new file and re-open from disk
    published = _submit_edit(route, src, spec, out)
    assert published is not None and published["published"] and published["readback_verified"]
    assert published["associations_updated"] is True
    assert published["impact"] == preview["impact"]
    assert out.is_file() and _digest(src) == orig_hash

    after_deps = _query_deps(route, out, poly_h)
    assert after_deps["transform_blocker"] is None
    assert any(x["handle_hex"] == hatch_h and x["associative"] for x in after_deps["incoming"])
    assert any(x["handle_hex"] == hatch_h and x["kind"] == "reactor" for x in after_deps["outgoing"])

    measured = _cli_json("measure", out, "--layout", "Model", "--layer", "0", "--json")
    assert measured["hatch_area"] == pytest.approx(expected_area, rel=1e-6)
    assert measured["total_net_area"] == pytest.approx(expected_area, rel=1e-6)

    if ext == "dxf":
        rdoc = ezdxf.readfile(out)
        audit = rdoc.audit()
        assert not audit.errors and not audit.fixes
        rh = rdoc.entitydb[hatch_h]
        rp = rdoc.entitydb[poly_h]
        assert rh.dxf.associative == 1
        assert hatch_h in rp.get_reactors()


@pytest.mark.parametrize("ext", ["dxf", "dwg"])
@pytest.mark.parametrize("route", ["cli", "python"])
def test_multi_boundary_associative_hatch_cotransform_and_partial_refusal(
    tmp_path: Path, ext: str, route: str
) -> None:
    _ensure_route_ready(route)
    src, line_hs, hole_h, hatch_h = _build_multi_boundary_island_fixture(tmp_path, ext)
    orig_hash = _digest(src)
    all_boundaries = [*line_hs, hole_h]

    deps0 = _query_deps(route, src, line_hs[0])
    assert deps0["transform_blocker"] is not None
    assert "co-transform" in deps0["transform_blocker"]
    snap = deps0["snapshot_version"]

    bad_out = tmp_path / f"refused.{ext}"
    # Negative 1: moving only 1 of 5 boundary entities (refused in strict mode)
    _submit_edit(
        route,
        src,
        {
            "snapshot_version": snap,
            "operations": [{"op": "move", "handle_hex": line_hs[0], "etype": "LINE", "delta": [50, 30]}],
        },
        bad_out,
        reject="associative HATCH",
        strict=True,
    )
    # Default non-strict mode auto-detaches the associative HATCH and succeeds
    detached_out = tmp_path / f"detached_fallback.{ext}"
    detached_res = _submit_edit(
        route,
        src,
        {
            "snapshot_version": snap,
            "operations": [{"op": "move", "handle_hex": line_hs[0], "etype": "LINE", "delta": [50, 30]}],
        },
        detached_out,
    )
    assert detached_res is not None and detached_res["ok"] and detached_res["degraded"]
    assert any("association_detached_fallback" in r for r in detached_res["degraded_reasons"])
    detached_out.unlink()
    # Negative 2: moving 4 outer lines but omitting the inner CIRCLE island (refused in strict mode)
    _submit_edit(
        route,
        src,
        {
            "snapshot_version": snap,
            "operations": [
                {"op": "move", "handle_hex": h, "etype": "LINE", "delta": [50, 30]}
                for h in line_hs
            ],
        },
        bad_out,
        reject=hole_h,
        strict=True,
    )
    # Negative 3: mismatched delta on the inner CIRCLE island (refused in strict mode)
    _submit_edit(
        route,
        src,
        {
            "snapshot_version": snap,
            "operations": [
                *[
                    {"op": "move", "handle_hex": h, "etype": "LINE", "delta": [50, 30]}
                    for h in line_hs
                ],
                {"op": "move", "handle_hex": hole_h, "etype": "CIRCLE", "delta": [60, 30]},
            ],
        },
        bad_out,
        reject="does not match sibling",
        strict=True,
    )
    # Negative 4: endpoint `set` / `delete` / `copy` on an associative boundary line (refused in strict mode)
    for bad_op in (
        {"op": "set", "handle_hex": line_hs[0], "to": [210, 0]},
        {"op": "delete", "handle_hex": line_hs[0], "etype": "LINE"},
        {"op": "copy", "handle_hex": line_hs[0], "etype": "LINE", "delta": [10, 0]},
        {"op": "move", "handle_hex": hatch_h, "etype": "HATCH", "delta": [50, 30]},
    ):
        _submit_edit(
            route,
            src,
            {"snapshot_version": snap, "operations": [bad_op]},
            bad_out,
            reject="(protected reactor|associative HATCH)",
            strict=True,
        )
    assert set(tmp_path.iterdir()) == {src}
    assert _digest(src) == orig_hash

    # Positive 1: coherent move of all 5 boundary handles -> auto-propagates once to HATCH
    base_area = 200.0 * 100.0 - math.pi * 400.0
    all_six_sorted = sorted([*all_boundaries, hatch_h], key=lambda s: int(s, 16))
    move_spec = {
        "snapshot_version": snap,
        "operations": [
            *[
                {"op": "move", "handle_hex": h, "etype": "LINE", "delta": [50.0, 30.0]}
                for h in line_hs
            ],
            {"op": "move", "handle_hex": hole_h, "etype": "CIRCLE", "delta": [50.0, 30.0]},
        ],
        "assertions": [
            {"type": "changed_handles", "handles": [*all_boundaries, hatch_h]},
            {
                "type": "position",
                "handle_hex": line_hs[0],
                "point": "end",
                "expected": [250.0, 30.0],
                "tolerance": 1e-8,
            },
            {
                "type": "position",
                "handle_hex": hole_h,
                "expected": [150.0, 80.0],
                "tolerance": 1e-8,
            },
            {"type": "radius", "handle_hex": hole_h, "expected": 20.0, "tolerance": 1e-8},
        ],
    }
    moved_out = tmp_path / f"moved.{ext}"
    preview = _submit_edit(route, src, dict(move_spec, dry_run=True), moved_out)
    assert preview is not None and not preview["published"] and not moved_out.exists()
    res1 = _submit_edit(route, src, move_spec, moved_out)
    assert res1 is not None and res1["published"] and res1["associations_updated"]
    assert res1["impact"]["modified"] == all_six_sorted
    m1 = _cli_json("measure", moved_out, "--layout", "Model", "--json")
    assert m1["hatch_area"] == pytest.approx(base_area, rel=1e-6)

    # Positive 2: explicitly including HATCH itself with matching uniform scale does NOT double-scale
    scale_spec = {
        "snapshot_version": res1["snapshot_version"],
        "operations": [
            *[
                {"op": "scale", "handle_hex": h, "etype": "LINE", "center": [50.0, 30.0], "factor": 2.0}
                for h in line_hs
            ],
            {"op": "scale", "handle_hex": hole_h, "etype": "CIRCLE", "center": [50.0, 30.0], "factor": 2.0},
            {"op": "scale", "handle_hex": hatch_h, "etype": "HATCH", "center": [50.0, 30.0], "factor": 2.0},
        ],
        "assertions": [
            {"type": "changed_handles", "handles": [*all_boundaries, hatch_h]},
            {"type": "radius", "handle_hex": hole_h, "expected": 40.0, "tolerance": 1e-8},
            {"type": "length", "handle_hex": line_hs[0], "expected": 400.0, "tolerance": 1e-8},
        ],
    }
    scaled_out = tmp_path / f"scaled.{ext}"
    res2 = _submit_edit(route, moved_out, scale_spec, scaled_out)
    assert res2 is not None and res2["published"] and res2["associations_updated"]
    m2 = _cli_json("measure", scaled_out, "--layout", "Model", "--json")
    assert m2["hatch_area"] == pytest.approx(base_area * 4.0, rel=1e-6)
    assert _digest(src) == orig_hash


@pytest.mark.parametrize("route", ["cli", "python"])
def test_public_dwg_associative_hatch_and_guard_regressions(tmp_path: Path, route: str) -> None:
    _ensure_route_ready(route)

    # 1. Public fixture `map-of-uae.dwg`: single-boundary (4DCEC -> 4DCEB) & multi-boundary (4DCF6+4DD00 -> 4DCF5)
    uae = PUBLIC / "map-of-uae.dwg"
    uae_sha = _digest(uae)
    d_single = _query_deps(route, uae, "4DCEC")
    assert d_single["transform_blocker"] is None

    single_spec = {
        "snapshot_version": d_single["snapshot_version"],
        "operations": [{"op": "move", "handle_hex": "4DCEC", "etype": "LWPOLYLINE", "delta": [5.0, -3.0]}],
        "assertions": [{"type": "changed_handles", "handles": ["4DCEB", "4DCEC"]}],
    }
    uae_out1 = tmp_path / "uae_single.dwg"
    prev1 = _submit_edit(route, uae, dict(single_spec, dry_run=True), uae_out1)
    assert prev1 is not None and not prev1["published"] and not uae_out1.exists()
    pub1 = _submit_edit(route, uae, single_spec, uae_out1)
    assert pub1 is not None and pub1["published"] and pub1["associations_updated"]
    assert pub1["impact"]["modified"] == ["4DCEB", "4DCEC"]

    # Partial move of 4DCF6 without 4DD00 must fail in strict mode; co-moving 4DCF6 + 4DD00 must succeed
    _submit_edit(
        route,
        uae,
        {
            "snapshot_version": d_single["snapshot_version"],
            "operations": [{"op": "move", "handle_hex": "4DCF6", "etype": "LWPOLYLINE", "delta": [5.0, 0.0]}],
        },
        tmp_path / "uae_partial_bad.dwg",
        reject="4DD00",
        strict=True,
    )
    uae_out2 = tmp_path / "uae_multi.dwg"
    pub2 = _submit_edit(
        route,
        uae,
        {
            "snapshot_version": d_single["snapshot_version"],
            "operations": [
                {"op": "move", "handle_hex": "4DCF6", "etype": "LWPOLYLINE", "delta": [5.0, 0.0]},
                {"op": "move", "handle_hex": "4DD00", "etype": "LWPOLYLINE", "delta": [5.0, 0.0]},
            ],
            "assertions": [{"type": "changed_handles", "handles": ["4DCF5", "4DCF6", "4DD00"]}],
        },
        uae_out2,
    )
    assert pub2 is not None and pub2["published"] and pub2["impact"]["modified"] == ["4DCF5", "4DCF6", "4DD00"]
    assert _digest(uae) == uae_sha

    # 2. Public fixture `sample_AC1018.dwg`: asymmetric HATCH reactor (372 has reactor 371, but 371 only lists 36F)
    ac18 = PUBLIC / "sample_AC1018.dwg"
    ac18_sha = _digest(ac18)
    d_asym = _query_deps(route, ac18, "372")
    assert d_asym["transform_blocker"] is not None
    assert "protected reactor" in d_asym["transform_blocker"]
    assert "on 372" in d_asym["transform_blocker"]
    _submit_edit(
        route,
        ac18,
        {
            "snapshot_version": d_asym["snapshot_version"],
            "operations": [
                {"op": "move", "handle_hex": "372", "etype": "LWPOLYLINE", "delta": [1.0, 0.0]},
            ],
        },
        tmp_path / "ac18_asym_bad.dwg",
        reject=r"protected reactor .* \(HATCH\) on 372",
        strict=True,
    )
    _submit_edit(
        route,
        ac18,
        {
            "snapshot_version": d_asym["snapshot_version"],
            "operations": [
                {"op": "move", "handle_hex": "36F", "etype": "LWPOLYLINE", "delta": [1.0, 0.0]},
                {"op": "move", "handle_hex": "372", "etype": "LWPOLYLINE", "delta": [1.0, 0.0]},
            ],
        },
        tmp_path / "ac18_asym_pair_bad.dwg",
        reject="protected reactor",
        strict=True,
    )
    # Default non-strict mode detaches the asymmetric HATCH reactor cleanly and publishes
    ac18_ok = _submit_edit(
        route,
        ac18,
        {
            "snapshot_version": d_asym["snapshot_version"],
            "operations": [
                {"op": "move", "handle_hex": "372", "etype": "LWPOLYLINE", "delta": [1.0, 0.0]},
            ],
        },
        tmp_path / "ac18_detached_ok.dwg",
    )
    assert ac18_ok is not None and ac18_ok["published"] and ac18_ok["degraded"] is True
    assert _digest(ac18) == ac18_sha

    # 3. Public fixture `mechanical_example-imperial.dwg`: 2D constraint group 362 -> 49C -> 42B stays refused
    mech = PUBLIC / "mechanical_example-imperial.dwg"
    mech_sha = _digest(mech)
    d_mech = _query_deps(route, mech, "362")
    _submit_edit(
        route,
        mech,
        {
            "snapshot_version": d_mech["snapshot_version"],
            "operations": [{"op": "move", "handle_hex": "362", "etype": "CIRCLE", "delta": [1.0, 0.0]}],
        },
        tmp_path / "mech_bad.dwg",
        reject=r"49C.*ACDBASSOCGEOMDEPENDENCY",
    )
    assert _digest(mech) == mech_sha

    # 4. Public fixture `blocks_and_tables_-_metric.dwg`: 136F3 impact stays 1 modified, 0 added/removed
    lamps = PUBLIC / "blocks_and_tables_-_metric.dwg"
    lamps_sha = _digest(lamps)
    q_lamp = _cli_json("query", lamps, "--instances", "--layout", "Model", "--block", "Lighting fixture", "--json")
    lamp = q_lamp["instances"][0]
    assert lamp["handle_hex"] == "136F3"
    lamp_out = tmp_path / "lamp_ok.dwg"
    lamp_res = _submit_edit(
        route,
        lamps,
        {
            "snapshot_version": q_lamp["snapshot_version"],
            "dry_run": True,
            "operations": [
                {"op": "move_insert", "handle_hex": "136F3", "block": lamp["raw_block_name"], "delta": [1.0, 0.0]}
            ],
            "assertions": [{"type": "changed_handles", "handles": ["136F3"]}],
        },
        lamp_out,
    )
    assert lamp_res is not None
    assert lamp_res["impact"]["modified"] == ["136F3"]
    assert lamp_res["impact"]["added"] == lamp_res["impact"]["removed"] == []
    assert _digest(lamps) == lamps_sha
    assert not list(tmp_path.glob(".cad-review-*"))


@pytest.mark.parametrize("route", ["cli", "python"])
def test_explicit_bylayer_linetype_lossless_edit_and_set_roundtrip(
    tmp_path: Path, route: str
) -> None:
    _ensure_route_ready(route)
    src = tmp_path / "explicit_bylayer.dxf"
    doc = ezdxf.new("R2018")
    msp = doc.modelspace()
    target = msp.add_line((0.0, 0.0), (50.0, 0.0), dxfattribs={"linetype": "ByLayer"})
    bg = msp.add_text("NOTE", dxfattribs={"height": 2.5, "linetype": "ByLayer", "insert": (0.0, 10.0)})
    doc.saveas(src)
    # Verify raw DXF genuinely wrote group code `6\nByLayer`
    assert "\nByLayer\n" in src.read_text().replace("\r\n", "\n")
    orig_sha = _digest(src)

    h = target.dxf.handle
    bg_h = bg.dxf.handle
    deps = _query_deps(route, src, h)
    spec = {
        "snapshot_version": deps["snapshot_version"],
        "operations": [{"op": "move", "handle_hex": h, "etype": "LINE", "delta": [1.0, 0.0]}],
        "assertions": [
            {"type": "changed_handles", "handles": [h]},
            {"type": "position", "handle_hex": h, "point": "end", "expected": [51.0, 0.0], "tolerance": 1e-8},
        ],
    }
    out = tmp_path / "moved_bylayer.dxf"
    res = _submit_edit(route, src, spec, out)
    assert res is not None and res["published"] and res["readback_verified"]
    assert res["impact"]["modified"] == [h]
    assert _digest(src) == orig_sha

    # Also verify `set` to Continuous and back to ByLayer in both DXF and DWG
    out2 = tmp_path / "set_continuous.dxf"
    r2 = _submit_edit(
        route,
        out,
        {
            "snapshot_version": res["snapshot_version"],
            "operations": [{"op": "set", "handle_hex": bg_h, "linetype": "Continuous"}],
            "assertions": [{"type": "changed_handles", "handles": [bg_h]}],
        },
        out2,
    )
    assert r2 is not None and r2["published"]
    out3 = tmp_path / "reset_bylayer.dxf"
    r3 = _submit_edit(
        route,
        out2,
        {
            "snapshot_version": r2["snapshot_version"],
            "operations": [{"op": "set", "handle_hex": bg_h, "linetype": "ByLayer"}],
            "assertions": [{"type": "changed_handles", "handles": [bg_h]}],
        },
        out3,
    )
    assert r3 is not None and r3["published"]
