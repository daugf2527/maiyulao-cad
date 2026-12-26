"""Regression tests for Wave 1 code-review fixes (#13.5, #13.6, #14.2-#14.4, #16.1-#16.3, #17.1)."""

import json
import os
import stat
import struct
import subprocess
import sys
import time
from pathlib import Path

import ezdxf
import pytest

REPO = Path(__file__).resolve().parents[1]


def cad_bin() -> str:
    env_bin = os.environ.get("MAIYULAO_CAD_BIN") or os.environ.get("CAD_BIN")
    if env_bin:
        return env_bin
    root = REPO / "rust/cadpeek_rs/target"
    return str(max(root.glob("*/maiyulao-cad"), key=lambda p: p.stat().st_mtime_ns))


def run_cli(*args, cwd=None, env=None):
    merged = os.environ.copy()
    if env:
        merged.update(env)
    return subprocess.run(
        [cad_bin(), *args],
        cwd=cwd,
        env=merged,
        capture_output=True,
        text=True,
        timeout=60,
    )


def _build_minimal_bigfont_shx() -> bytes:
    buf = bytearray(b"AutoCAD-86 bigfont 1.0\r\n\x1a")
    info_block = b"testfont\x00\x0a\x02\x00\x00"
    all_count = 1
    buf += struct.pack("<HHH", 8, all_count, 1)
    buf += struct.pack("<HH", 0x8140, 0xFEFE)
    data_offset = len(buf) + all_count * 8
    buf += struct.pack("<HHI", 0, len(info_block), data_offset)
    buf += info_block
    return bytes(buf)


def test_minsert_large_grid_clamped_not_rejected(tmp_path):
    """#17.1: 2000x1001 MINSERT must load cleanly under MAX_MINSERT_DIM clamping and report degradation."""
    doc = ezdxf.new("R2010")
    blk = doc.blocks.new("DOT")
    blk.add_point((0, 0))
    doc.modelspace().add_blockref(
        "DOT",
        (0, 0),
        dxfattribs={
            "column_count": 2000,
            "row_count": 1001,
            "column_spacing": 1,
            "row_spacing": 1,
        },
    )
    path = tmp_path / "minsert.dxf"
    doc.saveas(path)
    proc = run_cli("inspect", str(path), "--json")
    assert proc.returncode == 0, proc.stderr
    ins = json.loads(proc.stdout)["inspect"]
    assert ins["degraded"] is True
    assert "minsert_grid_clamped(1)" in ins["degraded_reasons"]
    assert ins["probe"]["minsert_clamped_count"] == 1


def test_evaluated_fields_deterministic_across_runs(tmp_path):
    """#13.5: Multiple `_text` fields owned by the same ACAD_FIELD dict must deterministically resolve TEXT entry."""
    doc = ezdxf.new("R2010")
    t = doc.modelspace().add_text("OLD", height=5).set_placement((0, 0))
    base = tmp_path / "field_base.dxf"
    doc.saveas(base)
    raw = base.read_text(encoding="utf-8")
    th = t.dxf.handle
    needle = f"  5\n{th}\n" if f"  5\n{th}\n" in raw else f"5\n{th}\n"
    assert needle in raw
    raw = raw.replace(needle, f"{needle}102\n{{ACAD_XDICTIONARY\n360\nF100\n102\n}}\n", 1)
    extra_objs = (
        f"DICTIONARY\n  5\nF100\n330\n{th}\n100\nAcDbDictionary\n281\n     1\n"
        f"  3\nACAD_FIELD\n360\nF101\n"
        f"  0\nDICTIONARY\n  5\nF101\n330\nF100\n100\nAcDbDictionary\n281\n     1\n"
        f"  3\nTEXT\n360\nF102\n"
        f"  0\nFIELD\n  5\nF102\n330\nF101\n100\nAcDbField\n  1\n_text\n  2\nAAAA\n"
        f" 90\n0\n 91\n0\n 92\n0\n 94\n0\n 95\n0\n 96\n0\n300\n\n  7\nAAAA\n"
        f"  0\nFIELD\n  5\nF103\n330\nF101\n100\nAcDbField\n  1\n_text\n  2\nBBBB\n"
        f" 90\n0\n 91\n0\n 92\n0\n 94\n0\n 95\n0\n 96\n0\n300\n\n  7\nBBBB\n"
        f"  0\nENDSEC\n  0\nEOF\n"
    )
    idx = raw.rfind("ENDSEC\n  0\nEOF")
    if idx == -1:
        idx = raw.rfind("ENDSEC\n0\nEOF")
    assert idx != -1
    dxf_path = tmp_path / "field_dup.dxf"
    dxf_path.write_text(raw[:idx] + extra_objs, encoding="utf-8")

    for _ in range(10):
        proc = run_cli("inspect", str(dxf_path), "--json")
        assert proc.returncode == 0, proc.stderr
        ef = json.loads(proc.stdout)["inspect"]["evaluated_fields"]
        assert len(ef) == 1
        assert ef[0]["field_handle"] == "F102"
        assert ef[0]["field_code"] == "AAAA"
        assert ef[0]["evaluated_text"] == "AAAA"


def test_serde_json_preserve_order_declared_explicitly():
    """#13.6: Workspace crates explicitly declare serde_json preserve_order feature."""
    for rel in [
        "rust/cadpeek_rs/Cargo.toml",
        "rust/crates/cad-enablers/Cargo.toml",
        "rust/crates/cad-json-projection/Cargo.toml",
        "rust/crates/cad-plugin-api/Cargo.toml",
        "rust/crates/cad-sidecar/Cargo.toml",
        "rust/crates/cad-standards/Cargo.toml",
    ]:
        text = (REPO / rel).read_text(encoding="utf-8")
        assert 'preserve_order' in text, f"{rel} missing explicit serde_json preserve_order"


def test_bare_filename_discovers_local_shx(tmp_path):
    """#14.2: Bare filename `d.dxf` and `./d.dxf` must discover local fonts/*.shx identically."""
    (tmp_path / "fonts").mkdir()
    (tmp_path / "fonts" / "font00.shx").write_bytes(_build_minimal_bigfont_shx())
    doc = ezdxf.new("R2010")
    doc.styles.add("S1", font="txt", dxfattribs={"bigfont": "font00.shx"})
    doc.modelspace().add_text("HELLO", height=5, dxfattribs={"style": "S1"}).set_placement((0, 0))
    doc.saveas(tmp_path / "d.dxf")

    p_bare = run_cli("inspect", "d.dxf", "--json", cwd=tmp_path)
    p_dot = run_cli("inspect", "./d.dxf", "--json", cwd=tmp_path)
    assert p_bare.returncode == 0 and p_dot.returncode == 0
    m_bare = json.loads(p_bare.stdout)["inspect"]["missing_shx_fonts"]
    m_dot = json.loads(p_dot.stdout)["inspect"]["missing_shx_fonts"]
    assert m_bare == m_dot
    assert "font00.shx" not in m_bare


@pytest.mark.skipif(sys.platform == "win32", reason="Unix permission bits only")
def test_atomic_outputs_respect_umask_and_existing_mode(tmp_path):
    """#14.3: NamedTempFile atomic publishes must honor umask and preserve existing file mode."""
    sample = str(REPO / "tests/fixtures/public_dwgs/lineweights.dwg")
    old_umask = os.umask(0o002)
    try:
        o_svg = tmp_path / "o.svg"
        o_pdf = tmp_path / "o.pdf"
        gj_dir = tmp_path / "gj"
        csv_dir = tmp_path / "csv"
        assert run_cli("render", sample, "-o", str(o_svg)).returncode == 0
        assert run_cli("render", sample, "-o", str(o_pdf)).returncode == 0
        assert run_cli("render", sample, "--tiles", "--format", "geojson", "-o", str(gj_dir)).returncode == 0
        assert run_cli("measure", sample, "--csv-dir", str(csv_dir)).returncode == 0

        for out in [o_svg, o_pdf, gj_dir / "features.geojson", csv_dir / "layers.csv", csv_dir / "blocks.csv"]:
            mode = stat.S_IMODE(out.stat().st_mode)
            assert mode == 0o664, f"{out.name} expected 0o664, got {oct(mode)}"

        # Overwriting an existing 0644 file must preserve 0644 instead of tightening to 0600.
        os.chmod(o_svg, 0o644)
        assert run_cli("render", sample, "-o", str(o_svg)).returncode == 0
        assert stat.S_IMODE(o_svg.stat().st_mode) == 0o644
    finally:
        os.umask(old_umask)


def test_tiles_viewer_sri_and_portable_paths(tmp_path):
    """#14.4: Tile index.html must include Leaflet 1.9.4 SRI hashes and no host absolute paths."""
    sample = str(REPO / "tests/fixtures/public_dwgs/lineweights.dwg")
    out_dir = tmp_path / "t_abs"
    proc = run_cli("render", sample, "--tiles", "-o", str(out_dir), "--max-zoom", "1", "--json")
    assert proc.returncode == 0, proc.stderr

    html = (out_dir / "index.html").read_text(encoding="utf-8")
    assert "sha256-p4NxAoJBhIIN+hmNHrzRCf9tD/miZyoHS5obTRR9BMY=" in html
    assert "sha256-20nQCchB9co0qIjJZRGuk2/Z9VM+kNiyxNV1lvTlZBo=" in html
    assert str(out_dir) not in html

    tilemap = json.loads((out_dir / "tilemap.json").read_text(encoding="utf-8"))
    assert tilemap["out_dir"] == "."
    assert tilemap["tilemap_path"] == "tilemap.json"
    assert tilemap["index_html_path"] == "index.html"
    assert str(out_dir) not in json.dumps(tilemap)


def test_mcp_query_pagination_avoids_doc_reparse():
    """#16.1: Paginated MCP cad_eval (cad.open/query) hits scene cache without reparsing doc under tiny doc cache."""
    xref_dwg = str(REPO / "tests/fixtures/public_dwgs/xref_office/new-office-layout-with-xref.dwg")
    env = os.environ.copy()
    env["CADPEEK_DOC_CACHE_MB"] = "1"
    proc = subprocess.Popen(
        [cad_bin(), "mcp"],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        env=env,
    )
    try:
        def rpc(msg):
            proc.stdin.write(json.dumps(msg) + "\n")
            proc.stdin.flush()
            return json.loads(proc.stdout.readline())

        rpc({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {"protocolVersion": "2024-11-05", "capabilities": {}, "clientInfo": {"name": "t", "version": "1"}},
        })
        proc.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}) + "\n")
        proc.stdin.flush()

        times = []
        for req_id, offset in enumerate((0, 50, 100, 150), start=2):
            code = f"return cad.query({json.dumps(xref_dwg)}, {{ types: 'LINE', limit: 50, offset: {offset} }});"
            t0 = time.perf_counter()
            res = rpc({
                "jsonrpc": "2.0",
                "id": req_id,
                "method": "tools/call",
                "params": {"name": "cad_eval", "arguments": {"code": code}},
            })
            times.append(time.perf_counter() - t0)
            payload = json.loads(res["result"]["content"][0]["text"])
            assert payload["ok"] is True
            assert len(payload["result"]["entities"]) == 50

        # Subsequent pages must be much faster than initial build (no full DWG reparse per page).
        assert max(times[1:]) < times[0] * 0.5, f"expected cached pagination speedup, got {times}"
    finally:
        proc.terminate()
        proc.wait(timeout=5)


def test_dxf_geodata_survives_non_utf8_bytes(tmp_path):
    """#16.2: Byte-based preflight & raw GEODATA scan must not stop early at GBK/non-UTF-8 bytes."""
    raw = (
        b"0\nSECTION\n2\nENTITIES\n"
        b"0\nTEXT\n8\n0\n10\n0\n20\n0\n40\n5\n1\n" + "中文标注".encode("gb18030") + b"\n"
        b"0\nLINE\n8\n0\n10\n0\n20\n0\n11\n100\n21\n0\n"
        b"0\nENDSEC\n"
        b"0\nSECTION\n2\nOBJECTS\n"
        b"0\nGEODATA\n90\n2\n70\n1\n"
        b"10\n0\n20\n0\n30\n0\n11\n500000\n21\n3500000\n31\n0\n"
        b"12\n0\n22\n1\n40\n1\n301\nEPSG:4547\n"
        b"0\nENDSEC\n0\nEOF\n"
    )
    path = tmp_path / "gbk_geodata.dxf"
    path.write_bytes(raw)
    proc = run_cli("inspect", str(path), "--json")
    assert proc.returncode == 0, proc.stderr
    geo = json.loads(proc.stdout)["inspect"]["geodata"]
    assert geo is not None
    assert geo["epsg"] == 4547


def test_audit_aec_with_axes_reuses_pipeline(tmp_path):
    """#16.3: audit --domain aec --with-axes succeeds cleanly with shared AxisGrid & TArch report."""
    sample = str(REPO / "tests/fixtures/public_dwgs/xref_office/new-office-layout-with-xref.dwg")
    proc = run_cli("audit", sample, "--domain", "aec", "--with-axes", "--json")
    assert proc.returncode == 0, proc.stderr
    data = json.loads(proc.stdout)
    assert data["ok"] is True
    assert "aec" in data
    assert "axis_grid_summary" in data
    assert "axes" in data["aec"] and "cross_check" in data["aec"] and "tarch" in data["aec"]
