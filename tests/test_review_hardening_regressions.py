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
