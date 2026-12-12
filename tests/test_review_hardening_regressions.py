"""Regression suite locking in all 5 review-identified defects and hardening gates:
1. P0: --strict-lossless writeback refuses cross-dir XREF breakage without overwriting target
2. P0: Degraded net area (damaged spline hole) NEVER reports partial net area as lower bound,
       layer closed_area, or layers.csv numeric value; exposes unified area_certainty
3. P1: Pagination snapshot_version covers attached XREFs (CLI + MCP reject stale cursor on XREF edit)
4. P1: Catalog verification + scan uses same verified descriptor (covered in Rust unit test + CLI smoke)
5. P1: Corrupt catalog.json manifest with multi-byte UTF-8 digest returns clean error, never panics (rc != 101)
"""
from __future__ import annotations

import csv
import json
import os
import subprocess
from pathlib import Path

import ezdxf
import pytest

REPO = Path(__file__).resolve().parents[1]


def _cli_bin() -> Path:
    for key in ("MAIYULAO_CAD_BIN", "CAD_BIN", "CADPEEK_CLI_BIN"):
        val = os.environ.get(key)
        if val and Path(val).is_file():
            return Path(val)
    dbg = REPO / "rust/cadpeek_rs/target/debug/maiyulao-cad"
    if dbg.is_file():
        return dbg
    return REPO / "rust/cadpeek_rs/target/release/maiyulao-cad"


def _run_cli(*args: str, env_extra: dict[str, str] | None = None, timeout: float = 60.0) -> tuple[int, dict | None, str, str]:
    env = os.environ.copy()
    if env_extra:
        env.update(env_extra)
    cp = subprocess.run(
        [str(_cli_bin()), *args],
        capture_output=True,
        text=True,
        env=env,
        timeout=timeout,
    )
    js = None
    try:
        js = json.loads(cp.stdout)
    except Exception:
        pass
    return cp.returncode, js, cp.stdout, cp.stderr


def _build_host_with_relative_xref(base_dir: Path) -> tuple[Path, Path]:
    xref_path = base_dir / "child_ref.dxf"
    xdoc = ezdxf.new("R2010")
    xdoc.modelspace().add_text("XREF_ENTITY_ONE", dxfattribs={"insert": (10.0, 10.0), "height": 5.0})
    xdoc.saveas(str(xref_path))

    host_path = base_dir / "host.dxf"
    hdoc = ezdxf.new("R2010")
    hdoc.modelspace().add_text("HOST_ENTITY_ONE", dxfattribs={"insert": (0.0, 50.0), "height": 5.0})
    hdoc.add_xref_def(filename="child_ref.dxf", name="CHILD_REF")
    hdoc.modelspace().add_blockref("CHILD_REF", insert=(0.0, 0.0))
    hdoc.saveas(str(host_path))
    return host_path, xref_path


def test_p0_strict_lossless_writeback_refuses_cross_dir_xref_breakage(tmp_path: Path) -> None:
    src_dir = tmp_path / "src_dir"
    other_dir = tmp_path / "other_dir"
    src_dir.mkdir()
    other_dir.mkdir()
    host_path, _ = _build_host_with_relative_xref(src_dir)

    # Same directory: relative XREF remains resolvable -> succeeds cleanly
    same_dir_out = src_dir / "host_annotated.dxf"
    rc_ok, js_ok, _, err_ok = _run_cli(
        "annotate",
        str(host_path),
        "--out",
        str(same_dir_out),
        "--note",
        "10,10,SAME_DIR_OK",
        "--strict-lossless",
        "--json",
    )
    assert rc_ok == 0, f"same-dir strict-lossless should succeed: {js_ok} {err_ok}"
    assert js_ok is not None and js_ok.get("ok") is True
    assert not js_ok.get("degraded"), f"unexpected degradation: {js_ok}"
    assert same_dir_out.is_file()

    # Cross directory: relative XREF breaks -> MUST fail with LOSSY_WRITE_REFUSED and keep sentinel intact
    cross_dir_out = other_dir / "existing_target.dxf"
    sentinel = b"SENTINEL_TARGET_MUST_NOT_BE_OVERWRITTEN\n"
    cross_dir_out.write_bytes(sentinel)

    rc_fail, js_fail, out_fail, err_fail = _run_cli(
        "annotate",
        str(host_path),
        "--out",
        str(cross_dir_out),
        "--note",
        "10,10,CROSS_DIR_MUST_FAIL",
        "--strict-lossless",
        "--json",
    )
    assert rc_fail != 0, f"cross-dir strict-lossless MUST fail when XREF breaks! got: {out_fail}"
    combined = f"{out_fail}\n{err_fail}"
    assert "LOSSY_WRITE_REFUSED" in combined or "writeback_xref_resolution_changed" in combined, combined
    assert cross_dir_out.read_bytes() == sentinel, "existing target file was overwritten despite strict-lossless refusal!"


def _write_rect_with_spline_hole(path: Path, corrupt_spline: bool) -> None:
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    # Outer 10x10 rectangle (area = 100)
    msp.add_lwpolyline([(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)], close=True, dxfattribs={"layer": "0"})
    # Inner 6x6 closed degree-1 spline square (area = 36): exact hole -> net area = 64
    pts = [(2.0, 2.0), (8.0, 2.0), (8.0, 8.0), (2.0, 8.0), (2.0, 2.0)]
    knots = [0.0, 0.0, 1.0, 2.0, 3.0, 4.0, 4.0]
    if corrupt_spline:
        # Broken non-monotonic / out-of-contract knot vector triggers spline evaluation failure
        knots = [5.0, 1.0, 4.0, 0.0, 2.0, 9.0, 3.0]
    msp.add_open_spline(control_points=pts, degree=1, knots=knots, dxfattribs={"layer": "0"})
    doc.saveas(str(path))


def test_p0_degraded_spline_hole_never_emits_false_lower_bound_or_layer_csv_area(tmp_path: Path) -> None:
    good_dxf = tmp_path / "good_hole.dxf"
    bad_dxf = tmp_path / "bad_hole.dxf"
    _write_rect_with_spline_hole(good_dxf, corrupt_spline=False)
    _write_rect_with_spline_hole(bad_dxf, corrupt_spline=True)

    # 1. Healthy drawing: exact/approximate net area = 64, layer closed_area = 64, CSV = 64.000
    rc_g, loops_g, _, err_g = _run_cli("measure", str(good_dxf), "--loops", "--json")
    assert rc_g == 0 and loops_g is not None, err_g
    assert loops_g["degraded"] is False
    assert loops_g["total_net_area"] == pytest.approx(64.0, abs=0.5)
    assert loops_g["area_certainty"] in ("exact", "approximate")

    good_csv_dir = tmp_path / "good_csv"
    rc_gs, stats_g, _, err_gs = _run_cli("measure", str(good_dxf), "--csv-dir", str(good_csv_dir), "--json")
    assert rc_gs == 0 and stats_g is not None, err_gs
    layer0_g = next(r for r in stats_g["by_layer"] if r["layer"] == "0")
    assert layer0_g["closed_area"] == pytest.approx(64.0, abs=0.5)

    good_csv = good_csv_dir / "layers.csv"
    with good_csv.open(encoding="utf-8-sig", newline="") as f:
        rows_g = list(csv.DictReader(f))
    row0_g = next(r for r in rows_g if r["layer"] == "0")
    assert float(row0_g["closed_area"]) == pytest.approx(64.0, abs=0.5)

    # 2. Damaged spline hole: net area unknown -> total_net_area=None, total_net_area_lower_bound=None (NOT 100!),
    #    layer closed_area=None, layers.csv closed_area="" (NOT 100.000!)
    rc_b, loops_b, _, err_b = _run_cli("measure", str(bad_dxf), "--loops", "--json")
    assert rc_b == 0 and loops_b is not None, err_b
    assert loops_b["degraded"] is True
    assert loops_b["total_net_area"] is None
    assert loops_b.get("total_net_area_lower_bound") is None, (
        f"missing hole can overestimate net area — MUST NOT report {loops_b.get('total_net_area_lower_bound')} as net lower bound!"
    )
    assert loops_b["total_gross_area_lower_bound"] == pytest.approx(100.0, abs=0.5)
    assert loops_b["area_certainty"] == "partial"

    bad_csv_dir = tmp_path / "bad_csv"
    rc_bs, stats_b, _, err_bs = _run_cli("measure", str(bad_dxf), "--csv-dir", str(bad_csv_dir), "--json")
    assert rc_bs == 0 and stats_b is not None, err_bs
    assert stats_b["area_certainty"] == "partial"
    layer0_b = next(r for r in stats_b["by_layer"] if r["layer"] == "0")
    assert layer0_b["closed_area"] is None, f"degraded layer closed_area must be None, got {layer0_b['closed_area']}"
    assert layer0_b["area_certainty"] == "partial"

    bad_csv = bad_csv_dir / "layers.csv"
    with bad_csv.open(encoding="utf-8-sig", newline="") as f:
        rows_b = list(csv.DictReader(f))
    row0_b = next(r for r in rows_b if r["layer"] == "0")
    assert row0_b["closed_area"] == "", f"degraded layers.csv closed_area must be empty, got {row0_b['closed_area']!r}"


def test_p1_pagination_snapshot_covers_attached_xrefs_cli_and_mcp(tmp_path: Path) -> None:
    host_path, xref_path = _build_host_with_relative_xref(tmp_path)
    host_bytes_before = host_path.read_bytes()

    # 1. CLI page 1 -> capture snapshot_version (2 total texts: host + xref)
    rc1, p1, _, err1 = _run_cli("query", str(host_path), "--type", "ANY_TEXT", "--limit", "1", "--offset", "0", "--json")
    assert rc1 == 0 and p1 is not None, err1
    assert p1["truncated"] is True and p1["next_offset"] == 1, p1
    assert len(p1["entities"]) == 1
    snap_v1 = p1["snapshot_version"]
    assert snap_v1

    # Mutate ONLY the attached XREF (keep host drawing byte-identical)
    xdoc2 = ezdxf.new("R2010")
    xdoc2.modelspace().add_text("XREF_ENTITY_ONE", dxfattribs={"insert": (10.0, 10.0), "height": 5.0})
    xdoc2.modelspace().add_text("XREF_ENTITY_TWO_NEW", dxfattribs={"insert": (10.0, 30.0), "height": 5.0})
    xdoc2.saveas(str(xref_path))
    assert host_path.read_bytes() == host_bytes_before

    # CLI page 2 with stale snap_v1 MUST reject with INPUT_CHANGED (no duplicate pagination!)
    rc2, p2, out2, err2 = _run_cli(
        "query",
        str(host_path),
        "--type",
        "ANY_TEXT",
        "--limit",
        "1",
        "--offset",
        "1",
        "--snapshot-version",
        snap_v1,
        "--json",
    )
    assert rc2 != 0, f"CLI must reject stale snapshot_version after XREF edit! got: {out2}"
    assert "INPUT_CHANGED" in f"{out2}\n{err2}" or "InputChanged" in f"{out2}\n{err2}"

    # 2. MCP stdio server must also reject stale snapshot_version on XREF-only edit
    proc = subprocess.Popen(
        [str(_cli_bin()), "mcp"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
    )
    try:
        assert proc.stdin is not None and proc.stdout is not None

        def rpc(req: dict) -> dict:
            proc.stdin.write(json.dumps(req) + "\n")
            proc.stdin.flush()
            line = proc.stdout.readline()
            assert line, "MCP server exited prematurely"
            return json.loads(line)

        rpc({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "test", "version": "1"}},
        })
        r1 = rpc({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "cad_query",
                "arguments": {"file": str(host_path), "types": ["ANY_TEXT"], "limit": 1, "offset": 0},
            },
        })
        res1 = json.loads(r1["result"]["content"][0]["text"])
        assert res1["truncated"] is True and res1["next_offset"] == 1, res1
        mcp_snap = res1["snapshot_version"]

        # Mutate XREF again while MCP server is live (host still untouched)
        xdoc3 = ezdxf.new("R2010")
        xdoc3.modelspace().add_text("XREF_ENTITY_ONE", dxfattribs={"insert": (10.0, 10.0), "height": 5.0})
        xdoc3.modelspace().add_text("XREF_ENTITY_TWO_NEW", dxfattribs={"insert": (10.0, 30.0), "height": 5.0})
        xdoc3.modelspace().add_text("XREF_ENTITY_THREE_NEW", dxfattribs={"insert": (10.0, 40.0), "height": 5.0})
        xdoc3.saveas(str(xref_path))

        r2 = rpc({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "cad_query",
                "arguments": {
                    "file": str(host_path),
                    "types": ["ANY_TEXT"],
                    "limit": 1,
                    "offset": 1,
                    "snapshot_version": mcp_snap,
                },
            },
        })
        assert r2["result"].get("isError") is True, f"MCP must flag stale XREF snapshot as error: {r2}"
        err_txt = r2["result"]["content"][0]["text"]
        assert "InputChanged" in err_txt or "INPUT_CHANGED" in err_txt, err_txt
    finally:
        proc.terminate()
        proc.wait(timeout=5)


def test_p1_corrupt_multibyte_catalog_manifest_returns_clean_error_no_panic(tmp_path: Path) -> None:
    in_dir = tmp_path / "in"
    out_dir = tmp_path / "cat"
    in_dir.mkdir()
    doc = ezdxf.new("R2010")
    doc.modelspace().add_text("CLEAN_ERR_TOKEN", dxfattribs={"insert": (0.0, 0.0), "height": 5.0})
    doc.saveas(str(in_dir / "s.dxf"))

    rc0, cat0, _, err0 = _run_cli("inspect", str(in_dir), "--out", str(out_dir), "--json")
    assert rc0 == 0 and cat0 is not None and cat0.get("ok") is True, err0

    # Corrupt catalog.json manifest checksum with multi-byte UTF-8 characters (previously caused Rust panic exit 101)
    manifest_p = out_dir / "catalog.json"
    data = json.loads(manifest_p.read_text(encoding="utf-8"))
    data["manifest"]["catalog_search_jsonl"]["xxh3_128"] = "中文非法校验值不是十六进制"
    manifest_p.write_text(json.dumps(data, ensure_ascii=False), encoding="utf-8")

    rc, js, out, err = _run_cli("query", str(out_dir), "--text", "CLEAN_ERR_TOKEN", "--json")
    assert rc != 101, f"CLI panicked on multi-byte corrupt manifest! stderr={err}"
    assert rc != 0, f"CLI must reject corrupt manifest! stdout={out}"
    combined = f"{out}\n{err}"
    assert "CatalogIntegrityError" in combined, combined
    assert "panicked at" not in combined, combined


def test_p0_missing_xref_degrades_measure_loops_and_audit_consistently(tmp_path: Path) -> None:
    """Host 10x10 outer rect (area 100) + XREF 6x6 inner hole (area 36):
    - XREF missing -> measure/loops/audit ALL refuse to report 100 as exact (`total_net_area=None`, `partial`, `missing_xrefs(1)`)
    - XREF present -> measure/loops/audit ALL report exact 64
    - XREF removed again -> measure/loops/audit ALL degrade again consistently.
    """
    xref_path = tmp_path / "hole_ref.dxf"
    host_path = tmp_path / "host_outer.dxf"
    backup_xref = tmp_path / "hole_ref.dxf.bak"

    xdoc = ezdxf.new("R2010")
    xdoc.modelspace().add_lwpolyline(
        [(2.0, 2.0), (8.0, 2.0), (8.0, 8.0), (2.0, 8.0)], close=True, dxfattribs={"layer": "0"}
    )
    xdoc.saveas(str(xref_path))

    hdoc = ezdxf.new("R2010")
    hdoc.modelspace().add_lwpolyline(
        [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)], close=True, dxfattribs={"layer": "0"}
    )
    hdoc.add_xref_def(filename="hole_ref.dxf", name="HOLE_REF")
    hdoc.modelspace().add_blockref("HOLE_REF", insert=(0.0, 0.0))
    hdoc.saveas(str(host_path))

    def _assert_degraded_missing() -> None:
        rc_m, m, _, err_m = _run_cli("measure", str(host_path), "--json")
        rc_l, l, _, err_l = _run_cli("measure", str(host_path), "--loops", "--json")
        rc_a, a, _, err_a = _run_cli("audit", str(host_path), "--json")
        assert rc_m == 0 and m is not None, err_m
        assert rc_l == 0 and l is not None, err_l
        assert rc_a == 0 and a is not None, err_a
        for label, payload, net_key in [
            ("measure", m, "total_net_area"),
            ("loops", l, "total_net_area"),
            ("audit", a, "total_net_area_cad"),
        ]:
            assert payload["degraded"] is True, f"{label} must be degraded when XREF is missing: {payload}"
            assert payload[net_key] is None, f"{label} must NOT report overestimated net area when XREF missing: {payload}"
            assert payload["area_certainty"] == "partial", f"{label} certainty={payload['area_certainty']}"
            assert any("missing_xrefs" in r for r in payload.get("degraded_reasons") or []), (
                f"{label} missing degraded reason: {payload.get('degraded_reasons')}"
            )
        layer0 = next(r for r in m["by_layer"] if r["layer"] == "0")
        assert layer0["closed_area"] is None
        assert layer0["area_certainty"] == "partial"

    def _assert_exact_64() -> None:
        rc_m, m, _, err_m = _run_cli("measure", str(host_path), "--json")
        rc_l, l, _, err_l = _run_cli("measure", str(host_path), "--loops", "--json")
        rc_a, a, _, err_a = _run_cli("audit", str(host_path), "--json")
        assert rc_m == 0 and m is not None, err_m
        assert rc_l == 0 and l is not None, err_l
        assert rc_a == 0 and a is not None, err_a
        assert m["total_net_area"] == pytest.approx(64.0, abs=1e-4)
        assert l["total_net_area"] == pytest.approx(64.0, abs=1e-4)
        assert a["total_net_area_cad"] == pytest.approx(64.0, abs=1e-4)
        assert m["area_certainty"] == "exact"
        assert l["area_certainty"] == "exact"
        assert a["area_certainty"] == "exact"
        assert m["degraded"] is False and l["degraded"] is False and a["degraded"] is False

    # 1. Remove XREF -> all 3 verbs degrade cleanly
    xref_path.rename(backup_xref)
    _assert_degraded_missing()

    # 2. Restore XREF -> all 3 verbs return exact 64
    backup_xref.rename(xref_path)
    _assert_exact_64()

    # 3. Remove XREF again -> all 3 verbs degrade cleanly again
    xref_path.rename(backup_xref)
    _assert_degraded_missing()


def test_p1_paperspace_layout1_certainty_parity_across_measure_loops_audit(tmp_path: Path) -> None:
    """Layout1 containing a spline hole must report identical `area_certainty == "approximate"`
    across `measure`, `measure --loops`, and `audit` (no output-layer re-derivation)."""
    dxf = tmp_path / "ps_spline_hole.dxf"
    doc = ezdxf.new("R2010")
    psp = doc.paperspace()
    psp.add_lwpolyline([(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)], close=True, dxfattribs={"layer": "0"})
    pts = [(2.0, 2.0), (8.0, 2.0), (8.0, 8.0), (2.0, 8.0), (2.0, 2.0)]
    knots = [0.0, 0.0, 1.0, 2.0, 3.0, 4.0, 4.0]
    psp.add_open_spline(control_points=pts, degree=1, knots=knots, dxfattribs={"layer": "0"})
    doc.saveas(str(dxf))

    rc_m, m, _, err_m = _run_cli("measure", str(dxf), "--layout", "Layout1", "--json")
    rc_l, l, _, err_l = _run_cli("measure", str(dxf), "--layout", "Layout1", "--loops", "--json")
    rc_a, a, _, err_a = _run_cli("audit", str(dxf), "--layout", "Layout1", "--json")
    assert rc_m == 0 and m is not None, err_m
    assert rc_l == 0 and l is not None, err_l
    assert rc_a == 0 and a is not None, err_a

    assert m["total_net_area"] == pytest.approx(64.0, abs=0.5)
    assert l["total_net_area"] == pytest.approx(64.0, abs=0.5)
    assert a["total_net_area_cad"] == pytest.approx(64.0, abs=0.5)
    assert m["area_certainty"] == "approximate", m
    assert l["area_certainty"] == "approximate", l
    assert a["area_certainty"] == "approximate", a
    assert m["paper"]["area_certainty"] == "approximate"
    assert l["paper"]["area_certainty"] == "approximate"


def test_p1_intersecting_circles_curve_boolean_reported_as_approximate(tmp_path: Path) -> None:
    """Two radius-10 circles with center distance 10 undergo polygonal Boolean union;
    even though error is tiny (~1.7e-4), kernel must report `area_certainty == "approximate"`, NOT `exact`.
    A single isolated circle (analytic π r²) remains `exact`."""
    pair_dxf = tmp_path / "intersecting_circles.dxf"
    doc = ezdxf.new("R2010")
    doc.modelspace().add_circle((0.0, 0.0), radius=10.0)
    doc.modelspace().add_circle((10.0, 0.0), radius=10.0)
    doc.saveas(str(pair_dxf))

    rc_m, m, _, err_m = _run_cli("measure", str(pair_dxf), "--json")
    rc_l, l, _, err_l = _run_cli("measure", str(pair_dxf), "--loops", "--json")
    rc_a, a, _, err_a = _run_cli("audit", str(pair_dxf), "--json")
    assert rc_m == 0 and m is not None, err_m
    assert rc_l == 0 and l is not None, err_l
    assert rc_a == 0 and a is not None, err_a

    # Analytic union of two r=10 circles at d=10: 2*pi*100 - (200*pi/3 - 50*sqrt(3)) = 505.481560857...
    assert m["total_net_area"] == pytest.approx(505.48156, abs=0.01)
    assert m["area_certainty"] == "approximate", f"intersecting circles boolean must be approximate, got {m['area_certainty']}"
    assert l["area_certainty"] == "approximate", f"loops intersecting circles must be approximate, got {l['area_certainty']}"
    assert a["area_certainty"] == "approximate", f"audit intersecting circles must be approximate, got {a['area_certainty']}"

    # Control: single isolated circle uses analytic π r² with zero discretization -> exact
    single_dxf = tmp_path / "single_circle.dxf"
    sdoc = ezdxf.new("R2010")
    sdoc.modelspace().add_circle((0.0, 0.0), radius=10.0)
    sdoc.saveas(str(single_dxf))
    rc_s, ms, _, err_s = _run_cli("measure", str(single_dxf), "--json")
    assert rc_s == 0 and ms is not None, err_s
    assert ms["total_net_area"] == pytest.approx(314.15926535, rel=1e-6)
    assert ms["area_certainty"] == "exact"


def test_p1_geometric_equivalence_circle_vs_2_4_8_arc_bulge_polylines(tmp_path: Path) -> None:
    """Identical intersecting circles (r=10, d=10) stored as native CIRCLE or 2/4/8-arc closed
    bulge LWPOLYLINEs must converge to the analytic union (~505.481560857) within <1e-5 relative error."""
    import math

    exact_union = 2.0 * math.pi * 100.0 - (200.0 * math.pi / 3.0 - 50.0 * math.sqrt(3.0))

    def _add_bulge_circle(msp, cx: float, cy: float, r: float, segments: int) -> None:
        bulge = math.tan(math.pi / (2.0 * segments))
        verts = []
        for k in range(segments):
            ang = 2.0 * math.pi * k / segments
            verts.append((cx + r * math.cos(ang), cy + r * math.sin(ang), 0.0, 0.0, bulge))
        msp.add_lwpolyline(verts, close=True)

    areas: dict[str, float] = {}
    for label, segs in [("circle", 0), ("bulge_2", 2), ("bulge_4", 4), ("bulge_8", 8)]:
        p = tmp_path / f"pair_{label}.dxf"
        doc = ezdxf.new("R2010")
        msp = doc.modelspace()
        if segs == 0:
            msp.add_circle((0.0, 0.0), radius=10.0)
            msp.add_circle((10.0, 0.0), radius=10.0)
        else:
            _add_bulge_circle(msp, 0.0, 0.0, 10.0, segs)
            _add_bulge_circle(msp, 10.0, 0.0, 10.0, segs)
        doc.saveas(str(p))

        rc, js, _, err = _run_cli("measure", str(p), "--json")
        assert rc == 0 and js is not None, err
        assert js["area_certainty"] == "approximate", f"{label}: {js}"
        area = js["total_net_area"]
        assert area is not None
        rel_err = abs(area - exact_union) / exact_union
        assert rel_err < 1e-5, f"{label}: area={area}, exact={exact_union}, rel_err={rel_err:.6%}"
        areas[label] = area

    spread = max(areas.values()) - min(areas.values())
    assert spread < 1e-3, f"geometric equivalence spread too wide across representations: {areas}"


def test_p1_uninserted_sandbox_xref_does_not_degrade_area_and_inserted_clears_derived_fields(
    tmp_path: Path,
) -> None:
    """1. An uninserted orphan XREF definition pointing outside the sandbox must NOT degrade
       area measurements of the active layout (matching uninserted normal missing XREF behavior).
       2. Once that sandbox-blocked XREF is actually inserted, measure/loops/audit degrade AND
       clear ALL derived area fields including `header_insunits_area_m2`."""
    sub = tmp_path / "sub"
    sub.mkdir()
    outside = tmp_path / "outside_hole.dxf"
    odoc = ezdxf.new("R2010")
    odoc.modelspace().add_lwpolyline([(2.0, 2.0), (8.0, 2.0), (8.0, 8.0), (2.0, 8.0)], close=True)
    odoc.saveas(str(outside))

    # Case A: Uninserted sandbox-blocked XREF definition only
    uninserted_dxf = sub / "uninserted_sbx.dxf"
    doc_a = ezdxf.new("R2010", setup=True)
    doc_a.header["$INSUNITS"] = 6  # Meters
    doc_a.modelspace().add_lwpolyline([(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)], close=True)
    doc_a.add_xref_def(filename="../outside_hole.dxf", name="SBX_ORPHAN")
    doc_a.saveas(str(uninserted_dxf))

    rc_ma, ma, _, err_ma = _run_cli("measure", str(uninserted_dxf), "--json")
    rc_la, la, _, err_la = _run_cli("measure", str(uninserted_dxf), "--loops", "--json")
    rc_aa, aa, _, err_aa = _run_cli("audit", str(uninserted_dxf), "--json")
    assert rc_ma == 0 and ma is not None, err_ma
    assert rc_la == 0 and la is not None, err_la
    assert rc_aa == 0 and aa is not None, err_aa
    assert ma["degraded"] is False and ma["area_certainty"] == "exact"
    assert ma["total_net_area"] == pytest.approx(100.0, abs=1e-4)
    assert la["degraded"] is False and la["area_certainty"] == "exact"
    assert la["total_net_area"] == pytest.approx(100.0, abs=1e-4)
    assert aa["degraded"] is False and aa["area_certainty"] == "exact"
    assert aa["total_net_area_cad"] == pytest.approx(100.0, abs=1e-4)

    # Case B: Actually inserted sandbox-blocked XREF -> degrades AND clears ALL derived area fields
    inserted_dxf = sub / "inserted_sbx.dxf"
    doc_b = ezdxf.new("R2010", setup=True)
    doc_b.header["$INSUNITS"] = 6  # Meters
    doc_b.modelspace().add_lwpolyline([(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)], close=True)
    doc_b.add_xref_def(filename="../outside_hole.dxf", name="SBX_ACTIVE")
    doc_b.modelspace().add_blockref("SBX_ACTIVE", insert=(0.0, 0.0))
    doc_b.saveas(str(inserted_dxf))

    rc_mb, mb, _, err_mb = _run_cli("measure", str(inserted_dxf), "--json")
    rc_lb, lb, _, err_lb = _run_cli("measure", str(inserted_dxf), "--loops", "--json")
    rc_ab, ab, _, err_ab = _run_cli("audit", str(inserted_dxf), "--json")
    assert rc_mb == 0 and mb is not None, err_mb
    assert rc_lb == 0 and lb is not None, err_lb
    assert rc_ab == 0 and ab is not None, err_ab

    assert mb["degraded"] is True and mb["area_certainty"] == "partial"
    assert mb["total_net_area"] is None
    assert mb["total_closed_area"] is None
    assert mb.get("total_net_area_m2") is None
    assert mb.get("total_net_area_m2_declared") is None
    assert mb.get("header_insunits_area_m2") is None, f"derived header_insunits_area_m2 leaked: {mb}"
    assert mb.get("area_m2_confidence") == "unavailable"
    assert not mb.get("scale_zones")
    layer0 = next(r for r in mb["by_layer"] if r["layer"] == "0")
    assert layer0["closed_area"] is None

    assert lb["degraded"] is True and lb["area_certainty"] == "partial"
    assert lb["total_net_area"] is None
    assert lb.get("header_insunits_area_m2") is None
    assert ab["degraded"] is True and ab["area_certainty"] == "partial"
    assert ab["total_net_area_cad"] is None


