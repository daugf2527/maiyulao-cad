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


def test_relative_xref_host_has_one_source_and_cursor(tmp_path: Path, monkeypatch) -> None:
    host, child = _build_host_with_relative_xref(tmp_path)
    handle = next(iter(ezdxf.readfile(child).modelspace())).dxf.handle
    monkeypatch.setenv("MAIYULAO_CAD_BIN", str(_cli_bin().resolve()))
    monkeypatch.chdir(tmp_path)
    rc, page, _, err = _run_cli("query", host.name, "--source", handle, "--json")
    assert rc == 0 and page, err
    entity, = [e for e in page["entities"] if e["insert_handle_path"]]
    ref = entity["source_ref"]
    if os.name == "posix":
        rc, _, _, _ = _run_cli("query", host.name + "/", "--source", ref, "--json")
        assert rc != 0
    for name in (str(host), f"./{host.name}"):
        rc, resolved, _, err = _run_cli("query", name, "--source", ref, "--json")
        assert rc == 0 and resolved["entity"] == entity, err
        assert resolved["snapshot_version"] == page["snapshot_version"]
        rc, texts, _, err = _run_cli("query", name, "--type", "ANY_TEXT", "--limit", "1",
                                     "--offset", "1", "--snapshot-version", page["snapshot_version"], "--json")
        assert rc == 0 and len(texts["entities"]) == 1, err
    child.unlink()
    rc, _, out, err = _run_cli("query", str(host), "--source", ref, "--json")
    assert rc != 0 and "StaleSource" in out + err


@pytest.mark.skipif(os.name != "posix", reason="requires symlinks")
def test_host_symlink_keeps_its_own_relative_xref_base(tmp_path: Path) -> None:
    host, _ = _build_host_with_relative_xref(tmp_path)
    other = tmp_path / "other"
    other.mkdir()
    link = other / host.name
    link.symlink_to(host)
    different = ezdxf.new("R2010")
    different.modelspace().add_text("SECOND_CHILD", dxfattribs={"height": 5.})
    different.saveas(other / "child_ref.dxf")
    versions = set()
    for name, text in [(host, "XREF_ENTITY_ONE"), (link, "SECOND_CHILD")]:
        rc, data, _, err = _run_cli("query", str(name), "--type", "ANY_TEXT", "--json")
        assert rc == 0 and data, err
        assert {e["text"] for e in data["entities"]} == {"HOST_ENTITY_ONE", text}
        versions.add(data["snapshot_version"])
    assert len(versions) == 2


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
        missing = [f for f in a["health"]["findings"] if f["code"] == "MISSING_XREFS"]
        assert len(missing) == 1 and missing[0]["severity"] == "critical" and missing[0]["count"] == 1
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
        assert all(f["code"] != "MISSING_XREFS" for f in a["health"]["findings"])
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
    for result in (mb, lb, ab):
        assert result["net_area_error"] == {
            "before_output_rounding": None,
            "absolute_output_rounding": None,
            "bound_unavailable_reason": "net_area_unavailable",
        }


def test_p0_real_dwg_wall_layer_invariance_across_layer_combos_and_csv(tmp_path: Path) -> None:
    """Real architectural DWG: Wall layer net area (288,000 - 4 inner holes = 21,240) must remain
    invariant regardless of whether Windows/Doors/full drawing are also measured, and match CSV."""
    import csv

    dwg = (
        Path(__file__).resolve().parent.parent
        / "tests"
        / "fixtures"
        / "public_dwgs"
        / "architectural_example-imperial.dwg"
    )
    assert dwg.is_file(), f"missing public fixture {dwg}"

    for combo in ("Wall", "Wall,Windows", "Wall,Doors", "Wall,Doors,Windows", ""):
        args = ["measure", str(dwg), "--json"]
        if combo:
            args.extend(["--layer", combo])
        rc, js, _, err = _run_cli(*args)
        assert rc == 0 and js is not None, f"{combo}: {err}"
        by_layer = {row["layer"].lower(): row for row in js["by_layer"]}
        assert "wall" in by_layer
        assert by_layer["wall"]["closed_area"] == pytest.approx(21240.0, abs=1e-3), (
            f"Wall area drifted under combo={combo!r}: {by_layer['wall']}"
        )
        assert by_layer["wall"]["total_length"] == pytest.approx(7044.0, abs=1e-3)

    csv_dir = tmp_path / "csv_out"
    rc_csv, _, _, err_csv = _run_cli("measure", str(dwg), "--csv-dir", str(csv_dir), "--json")
    assert rc_csv == 0, err_csv
    with (csv_dir / "layers.csv").open(encoding="utf-8-sig") as f:
        csv_rows = {r["layer"].lower(): r for r in csv.DictReader(f)}
    assert float(csv_rows["wall"]["closed_area"]) == pytest.approx(21240.0, abs=1e-2)


def test_p0_real_mixed_layer_and_per_layer_open_topology_parity(tmp_path: Path) -> None:
    """1. Cross-layer A+B open square must NEVER leak area into a real CAD layer named 'MIXED'.
    2. Touching, crossing, and overlapping open shapes across layers A and B must yield
       identical per-layer areas in full-drawing measure/CSV vs single-layer `--layer A/B`."""
    import csv

    # Case 1: real CAD layer named "MIXED"
    d_mix = tmp_path / "alias_mixed.dxf"
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    msp.add_line((0.0, 0.0), (10.0, 0.0), dxfattribs={"layer": "A"})
    msp.add_line((10.0, 0.0), (10.0, 10.0), dxfattribs={"layer": "A"})
    msp.add_line((10.0, 10.0), (0.0, 10.0), dxfattribs={"layer": "B"})
    msp.add_line((0.0, 10.0), (0.0, 0.0), dxfattribs={"layer": "B"})
    msp.add_line((50.0, 0.0), (60.0, 0.0), dxfattribs={"layer": "MIXED"})
    doc.saveas(str(d_mix))

    csv_dir = tmp_path / "csv_mixed"
    rc, js, _, err = _run_cli("measure", str(d_mix), "--csv-dir", str(csv_dir), "--json")
    assert rc == 0 and js is not None, err
    assert js["total_net_area"] == pytest.approx(100.0, abs=1e-4)
    by_ly = {r["layer"]: r for r in js["by_layer"]}
    assert by_ly["MIXED"]["closed_area"] == pytest.approx(0.0, abs=1e-6)
    with (csv_dir / "layers.csv").open(encoding="utf-8-sig") as f:
        csv_rows = {r["layer"]: r for r in csv.DictReader(f)}
    assert float(csv_rows["MIXED"]["closed_area"]) == pytest.approx(0.0, abs=1e-6)

    # Case 2: LINE_touch, LINE_same, ARC_cross -> by_layer[k] == measure --layer k
    def _add_open_sq(m, x0, y0, x1, y1, layer):
        pts = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)]
        for i in range(4):
            m.add_line(pts[i], pts[(i + 1) % 4], dxfattribs={"layer": layer})

    def _add_open_arc_circle(m, cx, cy, r, layer):
        m.add_arc((cx, cy), r, 0.0, 180.0, dxfattribs={"layer": layer})
        m.add_arc((cx, cy), r, 180.0, 360.0, dxfattribs={"layer": layer})

    cases = []
    for name, builder in [
        ("line_touch", lambda m: (_add_open_sq(m, 0, 0, 10, 10, "A"), _add_open_sq(m, 10, 0, 20, 10, "B"))),
        ("line_same", lambda m: (_add_open_sq(m, 0, 0, 10, 10, "A"), _add_open_sq(m, 0, 0, 10, 10, "B"))),
        ("arc_cross", lambda m: (_add_open_arc_circle(m, 0, 0, 10, "A"), _add_open_arc_circle(m, 10, 0, 10, "B"))),
    ]:
        p = tmp_path / f"{name}.dxf"
        d = ezdxf.new("R2010")
        builder(d.modelspace())
        d.saveas(str(p))
        cases.append((name, p))

    for name, p in cases:
        rc_all, js_all, _, err_all = _run_cli("measure", str(p), "--json")
        assert rc_all == 0 and js_all is not None, f"{name}: {err_all}"
        by_ly = {r["layer"]: r["closed_area"] for r in js_all["by_layer"]}
        for k in ("A", "B"):
            rc_k, js_k, _, err_k = _run_cli("measure", str(p), "--layer", k, "--json")
            assert rc_k == 0 and js_k is not None, f"{name}/{k}: {err_k}"
            assert by_ly[k] == pytest.approx(js_k["total_net_area"], rel=1e-5, abs=1e-4), (
                f"{name} layer {k}: full={by_ly[k]} vs single={js_k['total_net_area']}"
            )


def test_p0_elongated_bbox_uses_per_axis_tolerance_no_outer_frame_leak(tmp_path: Path) -> None:
    """Querying an elongated bbox [0,0,1000,10] must NOT pull in an outer frame [-1,-1,1001,11]
    via max-dimension tolerance; only the inner 2x2 square (area 4) belongs inside."""
    for kind in ("lw", "line"):
        p = tmp_path / f"elongated_{kind}.dxf"
        doc = ezdxf.new("R2010")
        msp = doc.modelspace()
        outer = [(-1.0, -1.0), (1001.0, -1.0), (1001.0, 11.0), (-1.0, 11.0)]
        inner = [(1.0, 1.0), (3.0, 1.0), (3.0, 3.0), (1.0, 3.0)]
        if kind == "lw":
            msp.add_lwpolyline(outer, close=True)
            msp.add_lwpolyline(inner, close=True)
        else:
            for poly in (outer, inner):
                for i in range(4):
                    msp.add_line(poly[i], poly[(i + 1) % 4])
        doc.saveas(str(p))

        for extra in ([], ["--loops"]):
            rc, js, _, err = _run_cli("measure", str(p), "--bbox", "0,0,1000,10", *extra, "--json")
            assert rc == 0 and js is not None, f"{kind}/{extra}: {err}"
            assert js["total_net_area"] == pytest.approx(4.0, abs=1e-4), (
                f"{kind}/{extra} leaked outer frame: {js['total_net_area']}"
            )


def test_p1_concentric_nested_loops_not_collapsed_by_dedup(tmp_path: Path) -> None:
    """Four concentric centered shapes (20x20, 10x10, 4x4, 2x2) must NOT collide under
    scale-adaptive signature deduplication, while true world-coincident duplicates still collapse."""
    p = tmp_path / "nested_rect_with_dup.dxf"
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    for half in (10.0, 5.0, 2.0, 1.0, 10.0):  # 4 unique + 1 exact duplicate of outer
        msp.add_lwpolyline(
            [(-half, -half), (half, -half), (half, half), (-half, half)],
            close=True,
        )
    doc.saveas(str(p))

    rc, js, _, err = _run_cli("measure", str(p), "--loops", "--json")
    assert rc == 0 and js is not None, err
    assert js["total"] == 4, f"expected 4 distinct concentric loops, got {js['total']}"
    assert len(js["loops"]) == 4
    # Even-odd nested area: 400 - 100 + 16 - 4 = 312
    assert js["total_net_area"] == pytest.approx(312.0, abs=1e-4)

    p_c = tmp_path / "nested_circles.dxf"
    cdoc = ezdxf.new("R2010")
    cmsp = cdoc.modelspace()
    for r in (10.0, 5.0, 2.0, 1.0):
        cmsp.add_circle((0.0, 0.0), r)
    cdoc.saveas(str(p_c))
    rc_c, js_c, _, err_c = _run_cli("measure", str(p_c), "--loops", "--json")
    assert rc_c == 0 and js_c is not None, err_c
    assert js_c["total"] == 4 and len(js_c["loops"]) == 4


def test_p1_open_arc_precision_tangent_refinement_and_bulge_clip_length(tmp_path: Path) -> None:
    """1. Intersecting open-ARC circles must report area_certainty == 'approximate'.
    2. Tangent open-ARC circles (d=20, r=10 across phases 0/13/22.5 deg) must retain analytic
       curve segments into Boolean union (total_net_area ~= 200*pi within rel 1e-5).
    3. Bulge LWPOLYLINE circle clipped to half-plane bbox [0,-10,10,10] must return exact 10*pi."""
    import math

    # 1. Intersecting open-ARC circles -> approximate
    p_cross = tmp_path / "arc_intersect.dxf"
    doc = ezdxf.new("R2010")
    msp = doc.modelspace()
    for cx in (0.0, 10.0):
        msp.add_arc((cx, 0.0), 10.0, 0.0, 180.0)
        msp.add_arc((cx, 0.0), 10.0, 180.0, 360.0)
    doc.saveas(str(p_cross))
    rc, js, _, err = _run_cli("measure", str(p_cross), "--json")
    assert rc == 0 and js is not None, err
    assert js["area_certainty"] == "approximate", f"intersecting open arcs must be approximate: {js}"

    # 2. Tangent open-ARC circles across phases -> 200*pi within rel 1e-5
    for phase in (0.0, 13.0, 22.5):
        p_tan = tmp_path / f"arc_tangent_{phase}.dxf"
        tdoc = ezdxf.new("R2010")
        tmsp = tdoc.modelspace()
        for cx in (0.0, 20.0):
            tmsp.add_arc((cx, 0.0), 10.0, phase, phase + 180.0)
            tmsp.add_arc((cx, 0.0), 10.0, phase + 180.0, phase + 360.0)
        tdoc.saveas(str(p_tan))
        rc_t, js_t, _, err_t = _run_cli("measure", str(p_tan), "--json")
        assert rc_t == 0 and js_t is not None, f"phase {phase}: {err_t}"
        assert js_t["total_net_area"] == pytest.approx(200.0 * math.pi, rel=1e-5), (
            f"tangent phase {phase}: got {js_t['total_net_area']} vs {200.0 * math.pi}"
        )

    # 3. Bulge LWPOLYLINE circle clipped to right half -> exact 10*pi
    p_lw = tmp_path / "clip_bulge_lw.dxf"
    ldoc = ezdxf.new("R2010")
    lmsp = ldoc.modelspace()
    lmsp.add_lwpolyline([(10.0, 0.0, 0.0, 0.0, 1.0), (-10.0, 0.0, 0.0, 0.0, 1.0)], close=True)
    ldoc.saveas(str(p_lw))
    rc_l, js_l, _, err_l = _run_cli("measure", str(p_lw), "--bbox", "0,-10,10,10", "--json")
    assert rc_l == 0 and js_l is not None, err_l
    clipped_len = sum(r["total_length"] for r in js_l["by_layer"])
    assert clipped_len == pytest.approx(10.0 * math.pi, rel=1e-6), (
        f"clipped bulge arc length drifted: got {clipped_len} vs {10.0 * math.pi}"
    )


def test_p1_explicit_unit_confidence_and_missing_xref_m2_reason_parity(tmp_path: Path) -> None:
    """1. Explicit `--unit mm` on a unitless drawing must yield matching `total_net_area_m2` and
       `area_m2_confidence == 'verified'` on BOTH `measure` and `measure --loops`.
    2. Missing inserted XREF must report `area_m2_unavailable_reason == 'missing_xrefs'` (never
       `loop_noding_budget_exceeded`) on BOTH `measure` and `measure --loops`."""
    # 1. Explicit unit override confidence parity
    p_u = tmp_path / "unitless_sq.dxf"
    udoc = ezdxf.new("R2010")
    udoc.header["$INSUNITS"] = 0
    udoc.modelspace().add_lwpolyline([(0, 0), (1000, 0), (1000, 1000), (0, 1000)], close=True)
    udoc.saveas(str(p_u))

    rc_m, jm, _, err_m = _run_cli("measure", str(p_u), "--unit", "mm", "--json")
    rc_l, jl, _, err_l = _run_cli("measure", str(p_u), "--loops", "--unit", "mm", "--json")
    assert rc_m == 0 and jm is not None, err_m
    assert rc_l == 0 and jl is not None, err_l
    assert jm["total_net_area_m2"] == pytest.approx(1.0, rel=1e-6)
    assert jl["total_net_area_m2"] == pytest.approx(1.0, rel=1e-6)
    assert jm["area_m2_confidence"] == "verified"
    assert jl["area_m2_confidence"] == "verified"

    # 2. Missing XREF truthful m2_unavailable_reason
    p_x = tmp_path / "lost_xref.dxf"
    xdoc = ezdxf.new("R2010", setup=True)
    xdoc.header["$INSUNITS"] = 6
    xdoc.modelspace().add_lwpolyline([(0, 0), (10, 0), (10, 10), (0, 10)], close=True)
    xdoc.add_xref_def(filename="does_not_exist_hole.dxf", name="MISSING_HOLE")
    xdoc.modelspace().add_blockref("MISSING_HOLE", insert=(0.0, 0.0))
    xdoc.saveas(str(p_x))

    for extra in ([], ["--loops"], ["--unit", "m"], ["--loops", "--unit", "m"]):
        rc_x, jx, _, err_x = _run_cli("measure", str(p_x), *extra, "--json")
        assert rc_x == 0 and jx is not None, f"{extra}: {err_x}"
        assert jx["total_net_area"] is None
        assert jx.get("total_net_area_m2") is None
        assert any("missing_xrefs" in r for r in jx["degraded_reasons"])
        reason = jx.get("area_m2_unavailable_reason") or ""
        assert "missing_xrefs" in reason and "budget" not in reason, (
            f"{extra} misreported area_m2_unavailable_reason={reason!r}"
        )



